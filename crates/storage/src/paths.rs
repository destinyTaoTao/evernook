//! Restrict storage before creating or reading a secret. Existing grants are never fixed up.
use crate::{Result, id};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[cfg(windows)]
#[path = "paths_windows.rs"]
mod platform;
#[cfg(unix)]
#[path = "paths_unix.rs"]
mod platform;

const UNSAFE: &str = "unsafe_runtime_permissions";

pub fn external(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err("absolute_runtime_path_required".into());
    }
    if path.file_name().is_none()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("unsafe_runtime_path".into());
    }
    platform::local(path)?;
    // Only canonicalize the parent. A symlink at the leaf must remain detectable.
    let parent = path.parent().ok_or("unsafe_runtime_path")?.canonicalize()?;
    let resolved =
        platform::normalized(parent).join(path.file_name().ok_or("unsafe_runtime_path")?);
    platform::local(&resolved)?;
    if resolved.ancestors().skip(1).any(|p| {
        p.join(".git").exists()
            && (p.join("crates/storage").exists() || p.join("src/evernook").exists())
    }) {
        return Err("runtime_inside_checkout".into());
    }
    match resolved.symlink_metadata() {
        Ok(meta) if platform::link(&meta) => return Err("unsafe_runtime_path".into()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    Ok(resolved)
}

pub fn provision_private_directory(path: &Path) -> Result<()> {
    let root = external(path)?;
    platform::create(&root)?;
    verify_private_directory(&root)
}

pub fn verify_private_directory(root: &Path) -> Result<()> {
    check(&external(root)?, true)
}

pub fn verify_private_file(path: &Path) -> Result<()> {
    check(&external(path)?, false)
}

pub(crate) fn check(path: &Path, dir: bool) -> Result<()> {
    check_with_id(path, dir).map(|_| ())
}

pub(crate) fn check_with_id(path: &Path, dir: bool) -> Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    if platform::link(&meta) || (if dir { !meta.is_dir() } else { !meta.is_file() }) {
        return Err(UNSAFE.into());
    }
    platform::verify(path, dir, &meta)
}

pub fn create_private_file(path: &Path) -> Result<File> {
    let path = external(path)?;
    check(path.parent().ok_or(UNSAFE)?, true)?;
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)?;
    check(&path, false)?;
    Ok(file)
}

pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let path = external(path)?;
    if path.try_exists()? {
        check(&path, false)?;
    }
    let parent = path.parent().ok_or(UNSAFE)?;
    let tmp = parent.join(format!(".{}.tmp", id()));
    let mut file = create_private_file(&tmp)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
