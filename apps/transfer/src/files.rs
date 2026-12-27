//! Staging in a new private sibling directory also protects files whose final
//! parent is a shared build-output directory. Never replace an existing name.
use crate::INVALID;
use evernook_storage::{
    Result, create_private_file, external, id, provision_private_directory, verify_private_file,
};
use std::{
    fs::{self, File},
    io::{Read, Write},
    ops::RangeInclusive,
    path::Path,
};

pub fn bounded(path: &Path, sizes: RangeInclusive<u64>) -> Result<Vec<u8>> {
    let path = external(path)?;
    if !path.symlink_metadata()?.is_file() {
        return Err("regular_file_required".into());
    }
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if !sizes.contains(&size) {
        return Err(INVALID.into());
    }
    // The file can change after stat. Cap the read itself, and reject either
    // growth or truncation instead of silently accepting a different length.
    let mut bytes = Vec::with_capacity(size as usize + 1);
    file.take(size + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size {
        return Err(INVALID.into());
    }
    Ok(bytes)
}

pub fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let target = external(path)?;
    if target.try_exists()? {
        return Err("already_exists".into());
    }
    let parent = target.parent().ok_or("unsafe_runtime_path")?;
    let stage = parent.join(format!(".evernook-transfer-{}", id()));
    provision_private_directory(&stage)?;
    let pending = stage.join("pending");
    let result: Result<()> = (|| {
        let mut file = create_private_file(&pending)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // A competing receiver can win this race, but can't be overwritten.
        fs::hard_link(&pending, &target)?;
        Ok(())
    })();
    let unlink = fs::remove_file(&pending);
    let cleanup = fs::remove_dir(&stage);
    result?;
    unlink?;
    cleanup?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    verify_private_file(&target)
}
