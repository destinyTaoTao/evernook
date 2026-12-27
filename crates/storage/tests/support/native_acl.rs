//! Only call native ACL tools on a verified private object inside the caller's
//! fresh TempDir. Never print ACLs (they can include the local account name).
use evernook_storage::{Result, verify_private_directory, verify_private_file};
use std::{path::Path, process::Command};
use tempfile::TempDir;

fn run(command: &mut Command) -> Result<Vec<u8>> {
    let output = command.output()?;
    assert!(output.status.success(), "native ACL tool failed");
    Ok(output.stdout)
}

#[cfg(windows)]
fn acl(path: &Path, extra: Option<bool>) -> Result<Vec<u8>> {
    use std::{os::windows::process::CommandExt, path::PathBuf};
    let root = std::env::var_os("SystemRoot").ok_or("missing_system_root")?;
    let mut cmd = Command::new(PathBuf::from(root).join("System32/icacls.exe"));
    cmd.creation_flags(0x08000000).arg(path);
    if let Some(add) = extra {
        // Local System read access, on this object only.
        cmd.args(if add {
            ["/grant", "*S-1-5-18:R"]
        } else {
            ["/remove:g", "*S-1-5-18"]
        });
    }
    run(&mut cmd)
}

#[cfg(target_os = "macos")]
fn acl(path: &Path, extra: Option<bool>) -> Result<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    let dir = path.is_dir();
    assert_eq!(
        path.metadata()?.mode() & 0o7777,
        if dir { 0o700 } else { 0o600 }
    );
    if let Some(add) = extra {
        let entry = if dir {
            "everyone allow list"
        } else {
            "everyone allow read"
        };
        run(Command::new("/bin/chmod")
            .arg(if add { "+a" } else { "-a" })
            .arg(entry)
            .arg(path))
    } else {
        run(Command::new("/bin/ls").arg("-ldne").arg(path))
    }
}

/// The application must leave the foreign grant intact. Only the fixture
/// removes its own test entry, then the same operation must succeed again.
pub fn rejects_extra_acl(temp: &TempDir, path: &Path, load: impl Fn() -> Result<()>) -> Result<()> {
    let base = temp.path().canonicalize()?;
    let resolved = path.canonicalize()?;
    assert!(resolved != base && resolved.starts_with(&base));
    if path.is_dir() {
        verify_private_directory(path)?;
    } else {
        verify_private_file(path)?;
    }
    load()?;
    let initial = acl(path, None)?;
    acl(path, Some(true))?;
    let changed = acl(path, None)?;
    let refusal = load();
    let after = acl(path, None)?;
    acl(path, Some(false))?;
    assert!(initial != changed, "test permission was not applied");
    assert_eq!(
        refusal,
        Err("unsafe_runtime_permissions".into()),
        "{:?}",
        path.file_name()
    );
    assert!(changed == after, "application modified an existing ACL");
    load()
}
