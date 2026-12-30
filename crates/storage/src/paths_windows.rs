use super::*;
use std::{
    ffi::c_void,
    mem::size_of,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
};

fn wide(path: &Path) -> Result<Vec<u16>> {
    let mut buf: Vec<_> = path.as_os_str().encode_wide().collect();
    if buf.contains(&0) {
        return Err("unsafe_runtime_path".into());
    }
    buf.push(0);
    Ok(buf)
}

pub fn normalized(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) if s.as_bytes().get(1) == Some(&b':') => PathBuf::from(s),
        _ => path,
    }
}
pub fn link(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub fn local(path: &Path) -> Result<()> {
    let parts = wide(path)?;
    let drive = parts[0];
    if !(65..=90).contains(&drive) && !(97..=122).contains(&drive)
        || parts.get(1) != Some(&58)
        || !matches!(parts.get(2), Some(47 | 92))
        || parts[2..].contains(&58)
    {
        return Err("local_fixed_ntfs_required".into());
    }
    let root = [drive, 58, 92, 0];
    let mut fs = [0u16; 32];
    // SAFETY: root is NUL terminated and fs is the writable buffer of the supplied size.
    if unsafe {
        GetDriveTypeW(root.as_ptr()) != 3
            || GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            ) == 0
    } || fs[..5] != [78, 84, 70, 83, 0]
    {
        return Err("local_fixed_ntfs_required".into());
    }
    Ok(())
}

struct Owned(*mut c_void);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn user<T>(operation: impl FnOnce(PSID) -> Result<T>) -> Result<T> {
    let mut data = [0u64; 32];
    let mut size = 0;
    // SAFETY: -6 is the effective thread token pseudo-handle. The aligned buffer
    // holds TOKEN_USER and the variable-length SID for the duration of the call.
    unsafe {
        if GetTokenInformation(
            -6isize as _,
            TokenUser,
            data.as_mut_ptr().cast(),
            size_of::<[u64; 32]>() as u32,
            &mut size,
        ) == 0
        {
            return Err("runtime_permissions_unavailable".into());
        }
        let sid = (*data.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        if sid.is_null() || IsValidSid(sid) == 0 {
            return Err(UNSAFE.into());
        }
        operation(sid)
    }
}

pub fn create(path: &Path) -> Result<()> {
    let path = wide(path)?;
    // SAFETY: conversions return LocalAlloc-owned, NUL terminated SID text and
    // a descriptor. Each is kept live while used and freed via Owned.
    user(|sid| unsafe {
        let mut text = null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(UNSAFE.into());
        }
        let _text = Owned(text.cast());
        let mut sddl: Vec<_> = "D:P(A;OICI;FA;;;".encode_utf16().collect();
        while *text != 0 {
            sddl.push(*text);
            text = text.add(1);
        }
        sddl.extend([41, 0]);
        let mut desc = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut desc,
            null_mut(),
        ) == 0
        {
            return Err(UNSAFE.into());
        }
        let _descriptor = Owned(desc);
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: desc,
            bInheritHandle: 0,
        };
        if CreateDirectoryW(path.as_ptr(), &sa) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    })
}

pub fn verify(path: &Path, dir: bool, _meta: &fs::Metadata) -> Result<(u64, u64)> {
    let mut file_key = (0u64, 0u64);
    if !dir {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file remains open throughout the call and info is a writable output.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks > 1
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Err(UNSAFE.into());
        }
        // The name disappeared after open. Never validate a detached handle.
        // Only the SQLite sidecar check can retry a fresh lookup.
        if info.nNumberOfLinks == 0 {
            return Err("local_operation_failed".into());
        }
        file_key = (
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        );
    }
    let path = wide(path)?;
    // SAFETY: the validated ACL and ACE pointers point inside the live security
    // descriptor. Only ordinary access-allowed ACEs of the exact SID size pass.
    user(|sid| unsafe {
        let mut descriptor = null_mut();
        let mut acl = null_mut();
        let error = GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32).into());
        }
        let _descriptor = Owned(descriptor);
        if descriptor.is_null() || acl.is_null() || IsValidAcl(acl) == 0 {
            return Err(UNSAFE.into());
        }
        let (mut control, mut rev) = (0, 0);
        if dir
            && (GetSecurityDescriptorControl(descriptor, &mut control, &mut rev) == 0
                || control & SE_DACL_PROTECTED == 0)
        {
            return Err(UNSAFE.into());
        }
        let mut full = false;
        for i in 0..(*acl).AceCount {
            let mut ace = null_mut();
            if GetAce(acl, i as u32, &mut ace) == 0 || ace.is_null() {
                return Err(UNSAFE.into());
            }
            let header = ace.cast::<ACE_HEADER>();
            if (*header).AceType != 0 || u32::from((*header).AceSize) != 8 + GetLengthSid(sid) {
                return Err(UNSAFE.into());
            }
            let allow = ace.cast::<ACCESS_ALLOWED_ACE>();
            let actual = std::ptr::addr_of_mut!((*allow).SidStart).cast();
            if IsValidSid(actual) == 0 || EqualSid(sid, actual) == 0 {
                return Err(UNSAFE.into());
            }
            full |=
                (*header).AceFlags & 8 == 0 && (*allow).Mask & FILE_ALL_ACCESS == FILE_ALL_ACCESS;
        }
        if !full {
            return Err(UNSAFE.into());
        }
        Ok(file_key)
    })
}
