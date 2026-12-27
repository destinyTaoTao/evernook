use evernook_storage::*;
use std::fs;
use tempfile::TempDir;

#[test]
fn protect_local_files_and_reject_changed_layout() -> Result<()> {
    let temp = TempDir::new()?;
    assert_eq!(
        Ledger::create("relative").unwrap_err().0,
        "absolute_runtime_path_required"
    );
    let root = temp.path().join("book");
    let ledger = Ledger::create(&root)?;
    assert!(Ledger::create(&root).is_err());
    assert_eq!(Ledger::open(&root)?.identity, ledger.identity);
    assert!(
        ledger
            .read(|db| Ok(db.execute("DELETE FROM ledger", [])?))
            .is_err()
    );
    ledger.write(|db| Ok(db.execute("UPDATE ledger SET identity=?", [id()])?))?;
    assert!(ledger.read(|_| Ok(())).is_err());
    fs::remove_file(root.join(DATABASE))?;
    assert!(ledger.write(|_| Ok(())).is_err());
    assert!(!root.join(DATABASE).exists());
    Ok(())
}

#[test]
fn sqlite_sidecars_must_be_regular_private_files_even_during_reopen() -> Result<()> {
    let temp = TempDir::new()?;
    let book = Ledger::create(temp.path().join("book"))?;
    let ordinary = book.root.join("fixture");
    write_private(&ordinary, b"placeholder")?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let path = book.root.join(format!("{DATABASE}{suffix}"));
        fs::hard_link(&ordinary, &path)?;
        assert_eq!(
            book.read(|_| Ok(())).unwrap_err().0,
            "unsafe_runtime_permissions"
        );
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert_eq!(
            book.read(|_| Ok(())).unwrap_err().0,
            "unsafe_runtime_permissions"
        );
        fs::remove_dir(&path)?;
        assert_eq!(fs::read(&ordinary)?, b"placeholder");
    }
    book.read(|_| Ok(()))
}

#[test]
fn readers_can_reopen_a_wal_ledger_as_other_connections_close() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().join("book");
    let book = Ledger::create(&root)?;
    let other = Ledger::open(&root)?;
    let start = std::sync::Barrier::new(4);
    // Hand off to another reader just before the previous transaction and
    // connection finish closing. The last SQLite handle may unlink the WAL.
    let next = std::sync::Mutex::new(());
    std::thread::scope(|scope| {
        let mut readers = Vec::new();
        for reader in [&book, &other, &book, &other] {
            readers.push(scope.spawn(|| -> Result<()> {
                start.wait();
                // The detach race on APFS needs more hand-offs to surface.
                let rounds = if cfg!(target_os = "macos") { 1024 } else { 32 };
                for _ in 0..rounds {
                    let turn = next.lock().unwrap();
                    let key: String = reader.read(move |db| {
                        drop(turn);
                        Ok(db.query_row("SELECT identity FROM ledger", [], |r| r.get(0))?)
                    })?;
                    assert_eq!(key, reader.identity);
                }
                Ok(())
            }));
        }
        for reader in readers {
            reader.join().unwrap()?;
        }
        Ok(())
    })
}

#[test]
fn private_files_are_created_once_replaced_atomically_and_reverified() -> Result<()> {
    let temp = TempDir::new()?;
    let dir = temp.path().join("private");
    provision_private_directory(&dir)?;
    let p = dir.join("identity");
    write_private(&p, b"first")?;
    assert!(create_private_file(&p).is_err());
    verify_private_file(&p)?;
    write_private(&p, b"second")?;
    assert_eq!(fs::read(&p)?, b"second");
    let alias = dir.join("alias");
    fs::hard_link(&p, &alias)?;
    assert!(verify_private_file(&p).is_err());
    fs::remove_file(alias)?;
    assert!(verify_private_directory(&p).is_err());
    #[cfg(windows)]
    assert!(verify_private_directory(temp.path()).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644))?;
        assert!(verify_private_file(&p).is_err());
    }
    Ok(())
}

#[test]
fn pairing_is_atomic_role_separated_and_revocable() -> Result<()> {
    let temp = TempDir::new()?;
    let ledger = Ledger::create(temp.path().join("book"))?;
    for bad in [
        &[][..],
        &["private"],
        &["browse", "capture"],
        &["browse_jobs"],
        &["confirm", "recall"],
        &["admin"],
    ] {
        assert!(ledger.pair("reader", bad).is_err());
    }
    let first = ledger.pair("reader", &["recall", "private"])?;
    let rollback: Result<()> = ledger.write(|db| {
        pair_in(db, "reader", &["capture"])?;
        Err("rollback".into())
    });
    assert!(rollback.is_err());
    let p = ledger.read(|db| authorize(db, &first, "recall"))?;
    assert_eq!(p.entry, "reader");
    assert!(p.scopes.contains("private"));
    let new = ledger.pair("reader", &["private_confirm"])?;
    assert!(ledger.read(|db| authorize(db, &first, "recall")).is_err());
    ledger.read(|db| authorize(db, &new, "confirm"))?;
    assert!(ledger.read(|db| authorize(db, &new, "capture")).is_err());
    Ok(())
}

#[test]
fn reopening_a_v1_book_adds_missing_derived_tables_only_once() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().join("old");
    provision_private_directory(&root)?;
    drop(create_private_file(&root.join(DATABASE))?);
    let old = rusqlite::Connection::open(root.join(DATABASE))?;
    old.execute_batch(include_str!("../src/schema.sql"))?;
    old.execute("INSERT INTO ledger VALUES ('old',randomblob(32))", [])?;
    drop(old);
    let upgraded = Ledger::open(&root)?;
    assert_eq!(upgraded.identity, "old");
    let token = upgraded.pair("new-reader", &["recall"])?;
    let checkpoint = |ledger: &Ledger| {
        ledger.read(|db| {
            Ok(db.query_row("SELECT key FROM catalog_generation", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })?)
        })
    };
    let reopened = Ledger::open(root)?;
    assert_eq!(checkpoint(&upgraded)?, checkpoint(&reopened)?);
    reopened.read(|db| authorize(db, &token, "recall"))?;
    Ok(())
}
