//! Native checks on ephemeral NTFS or macOS ledger files, never a user profile.
#![cfg(any(windows, target_os = "macos"))]
#[path = "support/native_acl.rs"]
mod native_acl;

use evernook_storage::{
    DATABASE, Ledger, Result, authorize, provision_private_directory, verify_private_directory,
    verify_private_file, write_private,
};
use native_acl::rejects_extra_acl;
use std::{fs, path::Path};
use tempfile::TempDir;

fn check_book(temp: &TempDir, book: &Ledger, path: &Path) -> Result<()> {
    rejects_extra_acl(temp, path, || {
        // An already-open handle must reject the same paths as a new process.
        let opened = Ledger::open(&book.root).map(|new| assert_eq!(new.identity, book.identity));
        assert_eq!(book.read(|_| Ok(())), opened);
        opened
    })
}

#[test]
fn rejects_grants_on_existing_directory_database_and_live_sidecars() -> Result<()> {
    let temp = TempDir::new()?;
    let book = Ledger::create(temp.path().join("合成 ' $name 账本"))?;
    check_book(&temp, &book, &book.root)?;
    let path = book.root.join(DATABASE);
    check_book(&temp, &book, &path)?;
    book.write(|db| {
        db.execute("UPDATE ledger SET identity=identity", [])?;
        for suffix in ["-wal", "-shm"] {
            check_book(&temp, &book, &book.root.join(format!("{DATABASE}{suffix}")))?;
        }
        Ok(())
    })?;
    // Exercise the rollback journal path with a real, uncommitted page.
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "PRAGMA journal_mode=DELETE; BEGIN IMMEDIATE; UPDATE ledger SET identity='uncommitted'",
    )?;
    check_book(&temp, &book, &book.root.join(format!("{DATABASE}-journal")))?;
    db.execute_batch("ROLLBACK")?;
    drop(db);
    assert_eq!(Ledger::open(&book.root)?.identity, book.identity);
    Ok(())
}

#[test]
fn pooled_ledger_rejects_acl_grants_and_closes_cleanly() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().join("合成 池化 账本");
    Ledger::create(&root)?;
    let pooled = Ledger::open_pooled(&root, 4)?;
    // Warm reader, writer (creating live -wal/-shm), and data_version monitor.
    pooled.read(|_| Ok(()))?;
    pooled.write(|db| {
        db.execute("UPDATE ledger SET identity=identity", [])?;
        Ok(())
    })?;
    let _ = pooled.data_version()?;

    for path in [
        pooled.root.clone(),
        pooled.root.join(DATABASE),
        pooled.root.join(format!("{DATABASE}-wal")),
        pooled.root.join(format!("{DATABASE}-shm")),
    ] {
        rejects_extra_acl(&temp, &path, || {
            let read_res = pooled.read(|_| Ok(()));
            let write_res = pooled.write(|_| Ok(()));
            let dv_res = pooled.data_version().map(|_| ());
            assert_eq!(read_res, write_res);
            assert_eq!(read_res, dv_res);
            read_res
        })?;
    }

    pooled.close_pool();
    assert!(!pooled.is_pooled());
    fs::remove_file(pooled.root.join(DATABASE))?;
    assert!(!pooled.root.join(DATABASE).exists());
    Ok(())
}

#[test]
fn pairing_files_inherit_private_access_and_reject_additional_readers() -> Result<()> {
    let temp = TempDir::new()?;
    let ledger = Ledger::create(temp.path().join("book"))?;
    let profile = ledger.root.join("合成 配对");
    provision_private_directory(&profile)?;
    assert_eq!(
        provision_private_directory(&profile).unwrap_err().0,
        "already_exists"
    );
    #[cfg(windows)]
    {
        let child = profile.join("inherited");
        fs::write(&child, b"synthetic")?;
        verify_private_file(&child)?;
    }
    for scope in ["recall", "capture"] {
        let token = ledger.pair(&format!("fixture.{scope}"), &[scope])?;
        let path = profile.join(format!("{scope}.token"));
        write_private(&path, token.as_bytes())?;
        for object in [&profile, &path] {
            rejects_extra_acl(&temp, object, || {
                verify_private_directory(&profile)?;
                verify_private_file(&path)?;
                let current = fs::read_to_string(&path)?;
                ledger.read(|db| authorize(db, &current, scope))?;
                Ok(())
            })?;
        }
        assert!(fs::read_to_string(path)? == token);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn mac_rejects_shared_modes_links_and_non_regular_journals_without_repair() -> Result<()> {
    use std::{
        ffi::CString,
        os::unix::{
            ffi::OsStrExt,
            fs::{PermissionsExt, symlink},
        },
    };
    let temp = TempDir::new()?;
    let book = Ledger::create(temp.path().join("合成 账本"))?;
    let db = book.root.join(DATABASE);
    for (path, mode) in [(&book.root, 0o750), (&db, 0o644)] {
        let original = path.metadata()?.permissions();
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        assert_eq!(
            Ledger::open(&book.root).unwrap_err().0,
            "unsafe_runtime_permissions"
        );
        assert_eq!(path.metadata()?.permissions().mode() & 0o7777, mode);
        fs::set_permissions(path, original)?;
    }
    let alias = temp.path().join("alias");
    symlink(&book.root, &alias)?;
    assert_eq!(Ledger::open(alias).unwrap_err().0, "unsafe_runtime_path");
    let duplicate = temp.path().join("duplicate");
    fs::hard_link(db, &duplicate)?;
    assert_eq!(
        Ledger::open(&book.root).unwrap_err().0,
        "unsafe_runtime_permissions"
    );
    fs::remove_file(duplicate)?;
    let journal = book.root.join(format!("{DATABASE}-wal"));
    let name = CString::new(journal.as_os_str().as_bytes()).unwrap();
    // SAFETY: name is a live NUL-terminated path in a disposable directory.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert_eq!(
        Ledger::open(&book.root).unwrap_err().0,
        "unsafe_runtime_permissions"
    );
    fs::remove_file(&journal)?;
    symlink(temp.path().join("absent"), &journal)?;
    assert!(
        Ledger::open(&book.root)
            .unwrap_err()
            .0
            .starts_with("unsafe_runtime")
    );
    fs::remove_file(journal)?;
    assert_eq!(Ledger::open(&book.root)?.identity, book.identity);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn mac_backup_and_restored_ledger_remain_owner_only() -> Result<()> {
    let temp = TempDir::new()?;
    let book = Ledger::create(temp.path().join("原账本"))?;
    let snapshot = temp.path().join("snapshot.enk");
    let phrase = "synthetic-backup-only";
    evernook_storage::backup(&book, &snapshot, phrase)?;
    verify_private_file(&snapshot)?;
    let restored = evernook_storage::restore(&snapshot, &temp.path().join("恢复"), phrase)?;
    verify_private_directory(&restored.root)?;
    verify_private_file(&restored.root.join(DATABASE))?;
    assert_eq!(Ledger::open(&restored.root)?.identity, book.identity);
    Ok(())
}
