use super::*;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

pub fn normalized(path: PathBuf) -> PathBuf {
    path
}
pub fn link(meta: &fs::Metadata) -> bool {
    meta.is_symlink()
}
pub fn create(path: &Path) -> Result<()> {
    Ok(fs::DirBuilder::new().mode(0o700).create(path)?)
}

#[cfg(target_os = "macos")]
fn cpath(path: &Path) -> Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| "unsafe_runtime_path".into())
}

#[cfg(target_os = "macos")]
pub fn local(path: &Path) -> Result<()> {
    let parent = cpath(if path.is_dir() {
        path
    } else {
        path.parent().ok_or(UNSAFE)?
    })?;
    // SAFETY: statfs writes to a sufficiently large aligned buffer on success.
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    unsafe {
        if libc::statfs(parent.as_ptr(), info.as_mut_ptr()) != 0
            || info.assume_init().f_flags & (0x1000 | 0x200000) != 0x1000
        {
            return Err("local_volume_required".into());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn local(_: &Path) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn no_acl(path: &Path) -> Result<bool> {
    use std::ffi::{c_char, c_int, c_void};
    unsafe extern "C" {
        fn acl_get_link_np(path: *const c_char, kind: c_int) -> *mut c_void;
        fn acl_get_entry(acl: *mut c_void, id: c_int, entry: *mut *mut c_void) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }
    let path = cpath(path)?;
    // Darwin permits extended access even on a file with mode 0600.
    // SAFETY: the ACL belongs to this call until released with acl_free.
    unsafe {
        let acl = acl_get_link_np(path.as_ptr(), 0x100);
        if acl.is_null() {
            return Ok(io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT));
        }
        let mut entry = std::ptr::null_mut();
        let empty = acl_get_entry(acl, 0, &mut entry) == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL);
        acl_free(acl);
        Ok(empty)
    }
}
pub fn verify(_path: &Path, dir: bool, meta: &fs::Metadata) -> Result<(u64, u64)> {
    if meta.uid() != unsafe { libc::geteuid() }
        || (meta.mode() & 0o7777) != (if dir { 0o700 } else { 0o600 })
        || (!dir && meta.nlink() > 1)
    {
        return Err(UNSAFE.into());
    }
    // The last SQLite connection can unlink a sidecar during lstat.
    // A detached snapshot cannot establish access to the current name.
    if !dir && meta.nlink() == 0 {
        return Err("local_operation_failed".into());
    }
    #[cfg(target_os = "macos")]
    if !no_acl(_path)? {
        return Err(UNSAFE.into());
    }
    Ok(if dir {
        (0, 0)
    } else {
        (meta.dev(), meta.ino())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::OpenOptionsExt;

    #[test]
    fn detached_metadata_is_never_a_grant_or_a_second_hard_link() -> Result<()> {
        let temp = tempfile::TempDir::new()?;
        let path = temp.path().join("sidecar");
        // Use an unrelated fixture. Closing a second descriptor for a live
        // SQLite file can release process-scoped POSIX locks.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let alias = temp.path().join("alias");
        fs::hard_link(&path, &alias)?;
        assert_eq!(verify(&path, false, &file.metadata()?), Err(UNSAFE.into()));
        fs::remove_file(alias)?;
        verify(&path, false, &file.metadata()?)?;
        fs::remove_file(&path)?;
        let detached = file.metadata()?;
        assert_eq!(detached.nlink(), 0);
        assert_eq!(
            verify(&path, false, &detached),
            Err("local_operation_failed".into())
        );
        Ok(())
    }
}
