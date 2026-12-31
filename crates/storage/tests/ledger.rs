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

#[test]
fn v1_to_v2_migration_matches_fresh_schema_and_is_idempotent() -> Result<()> {
    let temp = TempDir::new()?;
    let fresh = Ledger::create(temp.path().join("fresh"))?;

    // Construct a v0.6.2-shaped v1 ledger (base schema + v1 extensions, user_version = 1).
    let old_root = temp.path().join("v1");
    provision_private_directory(&old_root)?;
    drop(create_private_file(&old_root.join(DATABASE))?);
    {
        let db = rusqlite::Connection::open(old_root.join(DATABASE))?;
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        db.execute_batch(include_str!("../src/schema.sql"))?;
        db.execute_batch(include_str!("../src/extensions.sql"))?;
        db.execute_batch(
            "CREATE TABLE action_facts(
                item TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
                fact TEXT NOT NULL, PRIMARY KEY(item,fact));",
        )?;
        db.execute("INSERT INTO ledger VALUES ('v1-book', randomblob(32))", [])?;
        pair_in(&db, "existing-reader", &["recall"])?;
        assert_eq!(migrations::schema_version(&db)?, 1);
    }

    let upgraded = Ledger::open(&old_root)?;
    assert_eq!(upgraded.identity, "v1-book");

    let schema_objects = |book: &Ledger| -> Result<Vec<(String, String, String)>> {
        book.read(|db| {
            let mut stmt = db.prepare(
                "SELECT type, name, tbl_name FROM sqlite_master
                 WHERE name NOT LIKE 'sqlite_%'
                 ORDER BY type, name, tbl_name",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    };

    assert_eq!(
        upgraded.read(migrations::schema_version)?,
        CURRENT_SCHEMA_VERSION
    );
    assert_eq!(
        fresh.read(migrations::schema_version)?,
        CURRENT_SCHEMA_VERSION
    );
    assert_eq!(schema_objects(&upgraded)?, schema_objects(&fresh)?);

    // Verify the 4 narrow/partial v2 indexes exist with expected partiality.
    upgraded.read(|db| {
        for (table, index, partial) in [
            ("memories", "memories_target", 1i64),
            ("memories", "memories_base", 1),
            ("memories", "memories_active_normal", 1),
            ("evidence", "evidence_recorded_id", 0),
        ] {
            let found: i64 = db.query_row(
                &format!("SELECT partial FROM pragma_index_list('{table}') WHERE name=?1"),
                [index],
                |r| r.get(0),
            )?;
            assert_eq!(found, partial, "unexpected partial flag for {index}");
        }
        Ok(())
    })?;

    // Reopening a migrated v2 ledger must be a clean no-op (no write commit).
    let monitor = rusqlite::Connection::open(old_root.join(DATABASE))?;
    let before_dv = data_version(&monitor)?;
    let reopened = Ledger::open(&old_root)?;
    assert_eq!(reopened.identity, "v1-book");
    assert_eq!(data_version(&monitor)?, before_dv);
    drop(monitor);

    // Dropping a v2 index and reopening restores it idempotently.
    reopened.write(|db| Ok(db.execute_batch("DROP INDEX memories_target")?))?;
    let repaired = Ledger::open(&old_root)?;
    assert_eq!(schema_objects(&repaired)?, schema_objects(&fresh)?);

    // Unsupported future schema versions are rejected fail-closed.
    repaired.write(|db| Ok(db.pragma_update(None, "user_version", 99)?))?;
    assert_eq!(Ledger::open(&old_root).unwrap_err().0, "unsupported_layout");
    Ok(())
}

#[test]
fn v3_to_v4_contentless_fts_rebuilds_from_raw_rows_and_deletes_by_rowid() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().join("v1-contentless");
    provision_private_directory(&root)?;
    drop(create_private_file(&root.join(DATABASE))?);
    let ev_visible_id = id();
    let ev_hidden_id = id();
    let mem_active_id = id();
    let mem_archived_id = id();
    {
        // Build a legacy v1 ledger with populated content-storing FTS5 tables.
        let db = rusqlite::Connection::open(root.join(DATABASE))?;
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        db.execute_batch(include_str!("../src/schema.sql"))?;
        db.execute_batch(include_str!("../src/extensions.sql"))?;
        db.execute(
            "INSERT INTO ledger VALUES ('fts-legacy', randomblob(32))",
            [],
        )?;
        let ts = now();
        db.execute(
            "INSERT INTO evidence VALUES (?1,'@notes','s','main','src1','user',?2,?2,0,'合成蓝盒编码 ZQ-404',randomblob(32),0)",
            rusqlite::params![&ev_visible_id, &ts],
        )?;
        db.execute(
            "INSERT INTO evidence VALUES (?1,'@notes','s','main','src2','user',?2,?2,0,'已隐藏旧编码 ZQ-999',randomblob(32),1)",
            rusqlite::params![&ev_hidden_id, &ts],
        )?;
        db.execute(
            "INSERT INTO original_search VALUES (?1, ?2)",
            rusqlite::params![&ev_visible_id, lexical::index_terms("合成蓝盒编码 ZQ-404")],
        )?;
        db.execute(
            "INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,state,decided)
             VALUES (?1,'fact','box.code','蓝盒编码 ZQ-404','assert',0,?2,?2,'active',?2)",
            rusqlite::params![&mem_active_id, &ts],
        )?;
        db.execute(
            "INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,state,decided)
             VALUES (?1,'episode','old.ep','归档旧记录 ZQ-888','assert',0,?2,?2,'archived',?2)",
            rusqlite::params![&mem_archived_id, &ts],
        )?;
        db.execute(
            "INSERT INTO memory_search VALUES (?1, ?2)",
            rusqlite::params![&mem_active_id, lexical::index_terms("蓝盒编码 ZQ-404")],
        )?;
        // Verify legacy schema has *_content shadow tables before upgrade.
        let has_content: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('original_search_content','memory_search_content')",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(has_content, 2);
    }

    // Opening upgrades cleanly to v4 with contentless FTS5 (`content=''`, `contentless_delete=1`).
    let book = Ledger::open(&root)?;
    assert_eq!(
        book.read(migrations::schema_version)?,
        CURRENT_SCHEMA_VERSION
    );
    book.read(|db| {
        let content_tables: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('original_search_content','memory_search_content')",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(content_tables, 0, "contentless FTS5 must have no *_content shadow tables");

        let expr = lexical::query_expression("ZQ-404", true);
        let ev_hit: String = db.query_row(
            "SELECT e.id FROM original_search s JOIN evidence e ON e.rowid = s.rowid WHERE original_search MATCH ?1",
            [&expr],
            |r| r.get(0),
        )?;
        assert_eq!(ev_hit, ev_visible_id);

        let hidden_expr = lexical::query_expression("ZQ-999", true);
        let hidden_hits: i64 = db.query_row(
            "SELECT count(*) FROM original_search WHERE original_search MATCH ?1",
            [&hidden_expr],
            |r| r.get(0),
        )?;
        assert_eq!(hidden_hits, 0);

        let mem_hit: String = db.query_row(
            "SELECT m.id FROM memory_search s JOIN memories m ON m.seq = s.rowid WHERE memory_search MATCH ?1",
            [&expr],
            |r| r.get(0),
        )?;
        assert_eq!(mem_hit, mem_active_id);

        let archived_expr = lexical::query_expression("ZQ-888", true);
        let archived_hits: i64 = db.query_row(
            "SELECT count(*) FROM memory_search WHERE memory_search MATCH ?1",
            [&archived_expr],
            |r| r.get(0),
        )?;
        assert_eq!(archived_hits, 0);
        Ok(())
    })?;

    // Suppressing evidence deletes by rowid in contentless FTS5 cleanly.
    book.hide(&ev_visible_id, false)?;
    book.read(|db| {
        let expr = lexical::query_expression("ZQ-404", true);
        let remaining: i64 = db.query_row(
            "SELECT count(*) FROM original_search WHERE original_search MATCH ?1",
            [&expr],
            |r| r.get(0),
        )?;
        assert_eq!(remaining, 0);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn pooled_ledger_supports_concurrent_reads_writes_data_version_and_cleanup() -> Result<()> {
    const _: fn() = || {
        fn assert_traits<T: Send + Sync + Clone + std::fmt::Debug>() {}
        assert_traits::<Ledger>();
    };

    let temp = TempDir::new()?;
    let root = temp.path().join("pooled");
    let created = Ledger::create(&root)?;
    let writer_token = created.pair("writer", &["capture", "recall"])?;
    let pooled = Ledger::open_pooled(&root, 4)?;
    assert!(pooled.is_pooled());
    assert!(format!("{pooled:?}").contains("pooled: true"));

    // Verify expected PRAGMAs on pooled reader and writer connections.
    pooled.read(|db| {
        assert_eq!(
            db.query_row("PRAGMA cache_size", [], |r| r.get::<_, i64>(0))?,
            -4096
        );
        assert_eq!(
            db.query_row("PRAGMA temp_store", [], |r| r.get::<_, i64>(0))?,
            2
        );
        assert_eq!(
            db.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            db.query_row("PRAGMA secure_delete", [], |r| r.get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            db.query_row("PRAGMA query_only", [], |r| r.get::<_, i64>(0))?,
            1
        );
        // Reads must reject writes even on pooled reader connections.
        assert!(db.execute("DELETE FROM ledger", []).is_err());
        Ok(())
    })?;
    pooled.write(|db| {
        assert_eq!(
            db.query_row("PRAGMA cache_size", [], |r| r.get::<_, i64>(0))?,
            -4096
        );
        assert_eq!(
            db.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            db.query_row("PRAGMA secure_delete", [], |r| r.get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            db.query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0))?,
            2
        );
        Ok(())
    })?;

    // Verify `prepare_cached` reuses prepared statements cleanly across pooled reads.
    for _ in 0..5 {
        let seen: String = pooled.read(|db| {
            let mut stmt = db.prepare_cached("SELECT identity FROM ledger")?;
            Ok(stmt.query_row([], |r| r.get(0))?)
        })?;
        assert_eq!(seen, pooled.identity);
    }

    // Verify data_version stability across reads and immediate invalidation on writes.
    let v1 = pooled.data_version()?;
    let v2 = pooled.data_version()?;
    assert_eq!(v1, v2);
    pooled.capture(
        &writer_token,
        &serde_json::json!({"session":"s","source":"e0","role":"user","text":"合成样本 A-1"}),
    )?;
    let v3 = pooled.data_version()?;
    assert_ne!(v2, v3);
    assert_eq!(pooled.data_version()?, v3);

    // Cross-connection write (simulating another CLI process running `pair`).
    let external_handle = Ledger::open(&root)?;
    let _rotated = external_handle.pair("other-cli", &["recall"])?;
    let v4 = pooled.data_version()?;
    assert_ne!(v3, v4);

    // Concurrent multi-threaded reads (> max_readers) + concurrent writes.
    let barrier = std::sync::Barrier::new(10);
    std::thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::new();
        for w in 0..2 {
            let book = pooled.clone();
            let token = writer_token.clone();
            let b = &barrier;
            handles.push(scope.spawn(move || -> Result<()> {
                b.wait();
                for i in 0..15 {
                    let ev = serde_json::json!({
                        "session": format!("s{w}"),
                        "source": format!("src-{w}-{i}"),
                        "role": "user",
                        "text": format!("合成并发记录 W{w}-{i}")
                    });
                    let receipt = book.capture(&token, &ev)?;
                    assert_eq!(receipt["created"], true);
                }
                Ok(())
            }));
        }
        for _ in 0..8 {
            let book = pooled.clone();
            let b = &barrier;
            handles.push(scope.spawn(move || -> Result<()> {
                b.wait();
                for _ in 0..25 {
                    let count: i64 = book.read(|db| {
                        let mut stmt = db.prepare_cached("SELECT count(*) FROM evidence")?;
                        Ok(stmt.query_row([], |r| r.get(0))?)
                    })?;
                    assert!(count >= 1);
                }
                Ok(())
            }));
        }
        for handle in handles {
            handle.join().unwrap()?;
        }
        Ok(())
    })?;

    let total: i64 =
        pooled.read(|db| Ok(db.query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))?))?;
    assert_eq!(total, 31);

    // Repeated purge (`hide(..., true)`) must reuse the pooled writer cleanly (temp.affected cleanup).
    let ids: Vec<String> = pooled.read(|db| {
        let mut stmt = db.prepare("SELECT id FROM evidence LIMIT 2")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    pooled.hide(&ids[0], true)?;
    pooled.hide(&ids[1], true)?;

    // Deferred WAL snapshot transaction must not block concurrent pooled writes.
    let entered = std::sync::Barrier::new(2);
    let write_done = std::sync::Barrier::new(2);
    std::thread::scope(|scope| -> Result<()> {
        let book = pooled.clone();
        let entered_ref = &entered;
        let done_ref = &write_done;
        let h = scope.spawn(move || -> Result<()> {
            book.deferred(|db| {
                let _n: i64 = db.query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))?;
                entered_ref.wait();
                done_ref.wait();
                Ok(())
            })
        });
        entered.wait();
        pooled.capture(
            &writer_token,
            &serde_json::json!({"session":"s","source":"concurrent-with-deferred","role":"user","text":"合成并发写入"}),
        )?;
        write_done.wait();
        h.join().unwrap()?;
        Ok(())
    })?;

    // Changing ledger identity must be caught immediately on pooled read/write/data_version.
    pooled.write(|db| Ok(db.execute("UPDATE ledger SET identity=?", [id()])?))?;
    assert_eq!(pooled.read(|_| Ok(())).unwrap_err().0, "ledger_changed");
    assert_eq!(pooled.write(|_| Ok(())).unwrap_err().0, "ledger_changed");
    assert_eq!(pooled.data_version().unwrap_err().0, "ledger_changed");

    // `close_pool()` must release all SQLite handles so file unlink succeeds on Windows.
    let clone = pooled.clone();
    pooled.close_pool();
    assert!(!pooled.is_pooled());
    assert!(!clone.is_pooled());
    fs::remove_file(root.join(DATABASE))?;
    assert!(!root.join(DATABASE).exists());

    // Dropping the last pooled `Ledger` must also release all handles cleanly.
    let root2 = temp.path().join("pooled-drop");
    Ledger::create(&root2)?;
    {
        let drop_book = Ledger::open_pooled(&root2, 2)?;
        drop_book.read(|_| Ok(()))?;
        drop_book.write(|db| {
            Ok(db
                .execute("UPDATE ledger SET identity=identity", [])
                .map(|_| ())?)
        })?;
        let _ = drop_book.data_version()?;
    }
    fs::remove_file(root2.join(DATABASE))?;
    assert!(!root2.join(DATABASE).exists());
    Ok(())
}

#[test]
fn prune_catalog_changes_preserves_watermark_and_monotonic_cursors() -> Result<()> {
    let temp = TempDir::new()?;
    let ledger = Ledger::create(temp.path().join("prune"))?;
    let token = ledger.pair("writer", &["capture"])?;

    // Empty catalog_changes is a safe no-op.
    assert_eq!(ledger.prune_catalog_changes(10)?, 0);

    for i in 0..10 {
        ledger.capture(
            &token,
            &serde_json::json!({
                "session": "s",
                "source": format!("n-{i}"),
                "role": "user",
                "text": format!("普通样本 {i}")
            }),
        )?;
    }
    for i in 0..5 {
        ledger.capture(
            &token,
            &serde_json::json!({
                "session": "s",
                "source": format!("p-{i}"),
                "role": "user",
                "privacy": 1,
                "text": format!("私密样本 {i}")
            }),
        )?;
    }

    let stats = |ceiling: i64| -> Result<(i64, i64, i64)> {
        ledger.read(|db| {
            Ok(db.query_row(
                "SELECT count(*), coalesce(min(seq),0), coalesce(max(seq),0)
                 FROM catalog_changes WHERE ceiling=?1",
                [ceiling],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
    };
    assert_eq!(stats(0)?, (10, 1, 10));
    assert_eq!(stats(1)?, (15, 1, 15));

    // Keeping last 4 retains exact 4 highest rows per ceiling and preserves max(seq).
    assert_eq!(ledger.prune_catalog_changes(4)?, 17);
    assert_eq!(stats(0)?, (4, 7, 10));
    assert_eq!(stats(1)?, (4, 12, 15));
    assert_eq!(
        ledger.read(|db| migrations::catalog_prune_floor(db, 0))?,
        6,
        "ceiling 0 prune floor must record highest deleted seq"
    );
    assert_eq!(
        ledger.read(|db| migrations::catalog_prune_floor(db, 1))?,
        11,
        "ceiling 1 prune floor must record highest deleted seq"
    );
    // Reopening after losing only the floor table recovers both independent watermarks.
    ledger.write(|db| Ok(db.execute_batch("DROP TABLE catalog_prune_floor")?))?;
    let reopened = Ledger::open(&ledger.root)?;
    reopened.read(|db| {
        let mut rows =
            db.prepare("SELECT ceiling,floor FROM catalog_prune_floor ORDER BY ceiling")?;
        let floors = rows
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(floors, vec![(0, 6), (1, 11)]);
        Ok(())
    })?;

    // Even with keep_last <= 0, the latest watermark row per ceiling is NEVER removed.
    assert_eq!(ledger.prune_catalog_changes(0)?, 6);
    assert_eq!(stats(0)?, (1, 10, 10));
    assert_eq!(stats(1)?, (1, 15, 15));
    assert_eq!(ledger.read(|db| migrations::catalog_prune_floor(db, 0))?, 9);
    assert_eq!(
        ledger.read(|db| migrations::catalog_prune_floor(db, 1))?,
        14
    );
    assert_eq!(ledger.prune_catalog_changes(-5)?, 0);
    assert_eq!(stats(0)?, (1, 10, 10));
    assert_eq!(stats(1)?, (1, 15, 15));
    // No-op prune must not advance the floor.
    assert_eq!(ledger.read(|db| migrations::catalog_prune_floor(db, 0))?, 9);
    assert_eq!(
        ledger.read(|db| migrations::catalog_prune_floor(db, 1))?,
        14
    );

    // Subsequent writes strictly advance beyond the preserved watermark (never regress).
    ledger.capture(
        &token,
        &serde_json::json!({
            "session": "s",
            "source": "after-prune",
            "role": "user",
            "text": "修剪后新样本"
        }),
    )?;
    assert_eq!(stats(0)?, (2, 10, 11));
    assert_eq!(stats(1)?, (2, 15, 16));

    // Handles non-contiguous seqs (gaps) accurately.
    ledger.write(|db| {
        db.execute(
            "INSERT INTO catalog_changes VALUES (0, 25, 'evidence', 'upsert', 'synthetic-gap')",
            [],
        )?;
        Ok(())
    })?;
    assert_eq!(ledger.prune_catalog_changes(2)?, 1);
    assert_eq!(stats(0)?, (2, 11, 25));
    Ok(())
}

#[test]
fn purge_removes_orphan_entities_while_keeping_still_referenced_entities() -> Result<()> {
    let temp = TempDir::new()?;
    let ledger = Ledger::create(temp.path().join("purge-entities"))?;
    let token = ledger.pair("entry", &["capture"])?;
    let ev_purge = ledger.capture(
        &token,
        &serde_json::json!({
            "session": "s",
            "source": "u1",
            "role": "user",
            "text": "清风手册的编号是 QF-901。"
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ev_keep = ledger.capture(
        &token,
        &serde_json::json!({
            "session": "s",
            "source": "u2",
            "role": "user",
            "text": "星桥手册依旧有效。"
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    ledger.write(|db| {
        let ts = "2026-12-30T12:00:00Z";
        db.execute(
            "INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,state,decided)
             VALUES ('m-purge','fact','f1','清风手册的编号是 QF-901','assert',0,?1,?1,'active',?1)",
            [ts],
        )?;
        db.execute(
            "INSERT INTO refs(memory,evidence,start,end) VALUES ('m-purge',?1,0,10)",
            [&ev_purge],
        )?;
        db.execute(
            "INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,state,decided)
             VALUES ('m-keep','fact','f2','星桥手册依旧有效','assert',0,?1,?1,'active',?1)",
            [ts],
        )?;
        db.execute(
            "INSERT INTO refs(memory,evidence,start,end) VALUES ('m-keep',?1,0,8)",
            [&ev_keep],
        )?;
        db.execute_batch(
            "INSERT INTO entities(id,canonical,kind,privacy) VALUES
                ('ent-only','清风手册','proper',0),
                ('ent-shared','星桥手册','proper',0);
             INSERT INTO entity_aliases(entity,alias,memory) VALUES
                ('ent-only','QF-901','m-purge'),
                ('ent-shared','星桥','m-keep');
             INSERT INTO entity_mentions(entity,memory,start,end) VALUES
                ('ent-only','m-purge',0,4),
                ('ent-shared','m-keep',0,4),
                ('ent-shared','m-purge',0,4);
             INSERT INTO entity_edges(src,predicate,dst,memory,valid_from,invalid_at,known_at,privacy) VALUES
                ('ent-only','related','ent-shared','m-purge','2026-12-30T12:00:00Z',NULL,'2026-12-30T12:00:00Z',0);",
        )?;
        Ok(())
    })?;

    ledger.hide(&ev_purge, true)?;

    ledger.read(|db| {
        let orphan_count: i64 = db.query_row(
            "SELECT count(*) FROM entities WHERE canonical LIKE '%清风手册%'",
            [],
            |r| r.get(0),
        )?;
        let kept_count: i64 = db.query_row(
            "SELECT count(*) FROM entities WHERE id='ent-shared'",
            [],
            |r| r.get(0),
        )?;
        let purge_mentions: i64 = db.query_row(
            "SELECT count(*) FROM entity_mentions WHERE memory='m-purge'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(orphan_count, 0, "purged entity canonical must not survive");
        assert_eq!(kept_count, 1, "still-referenced entity must survive");
        assert_eq!(purge_mentions, 0);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn purge_and_hide_scrub_contentless_fts_shadow_data_immediately() -> Result<()> {
    let temp = TempDir::new()?;
    let ledger = Ledger::create(temp.path().join("purge-fts-scrub"))?;
    let token = ledger.pair("entry", &["capture"])?;
    // Distinct CJK characters whose 6-hex-char UTF-8 encodings do not share a
    // leading prefix with surrounding tokens, so *_data byte presence is unambiguous.
    let purged_char = "龙";
    let hidden_char = "鹤";
    let kept_char = "竹";
    let ev_purge = ledger.capture(
        &token,
        &serde_json::json!({
            "session": "s",
            "source": "u1",
            "role": "user",
            "text": format!("绝密样本 {purged_char}")
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ev_hide = ledger.capture(
        &token,
        &serde_json::json!({
            "session": "s",
            "source": "u2",
            "role": "user",
            "text": format!("隐藏样本 {hidden_char}")
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    ledger.capture(
        &token,
        &serde_json::json!({
            "session": "s",
            "source": "u3",
            "role": "user",
            "text": format!("保留样本 {kept_char}")
        }),
    )?;
    ledger.write(|db| {
        let ts = "2026-12-30T12:00:00Z";
        let mem_body = format!("派生存证 {purged_char}");
        db.execute(
            "INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,state,decided)
             VALUES ('m-purge','fact','f1',?1,'assert',0,?2,?2,'active',?2)",
            rusqlite::params![&mem_body, ts],
        )?;
        let seq: i64 = db.query_row("SELECT seq FROM memories WHERE id='m-purge'", [], |r| {
            r.get(0)
        })?;
        db.execute(
            "INSERT INTO refs(memory,evidence,start,end) VALUES ('m-purge',?1,0,5)",
            [&ev_purge],
        )?;
        db.execute(
            "INSERT INTO memory_search(rowid,terms) VALUES (?1,?2)",
            rusqlite::params![seq, lexical::index_terms(&mem_body)],
        )?;
        Ok(())
    })?;

    // FTS5 prefix-compresses consecutive terms sharing leading `xe...` bytes,
    // so check the 4-hex-char suffix (`be99`, `b9a4`, `a1a5`) of each UTF-8
    // character — unambiguous in `*_data` before removal and absent afterward.
    let hex_suffix = |gram: &str| -> Vec<u8> {
        let mut out = Vec::with_capacity(gram.len() * 2);
        for b in gram.as_bytes() {
            out.extend_from_slice(format!("{b:02x}").as_bytes());
        }
        out[2..].to_vec()
    };
    let contains = |haystack: &[u8], needle: &[u8]| -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    };
    let purged_hex = hex_suffix(purged_char);
    let hidden_hex = hex_suffix(hidden_char);
    let kept_hex = hex_suffix(kept_char);

    let read_shadows = |ledger: &Ledger| -> Result<[Vec<u8>; 4]> {
        ledger.read(|db| {
            let collect = |sql: &str| -> Result<Vec<u8>> {
                let mut stmt = db.prepare(sql)?;
                let mut buf = Vec::new();
                let rows = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
                for row in rows {
                    buf.extend_from_slice(&row?);
                }
                Ok(buf)
            };
            Ok([
                collect("SELECT block FROM original_search_data")?,
                collect("SELECT term FROM original_search_idx")?,
                collect("SELECT block FROM memory_search_data")?,
                collect("SELECT term FROM memory_search_idx")?,
            ])
        })
    };

    // Sanity check: before removal, all three tokens are genuinely present in *_data.
    let [pre_orig, _, pre_mem, _] = read_shadows(&ledger)?;
    assert!(contains(&pre_orig, &purged_hex));
    assert!(contains(&pre_orig, &hidden_hex));
    assert!(contains(&pre_orig, &kept_hex));
    assert!(contains(&pre_mem, &purged_hex));

    // Purge ev_purge and suppress ev_hide.
    ledger.hide(&ev_purge, true)?;
    ledger.hide(&ev_hide, false)?;

    let [orig_data, orig_idx, mem_data, mem_idx] = read_shadows(&ledger)?;
    assert!(
        !contains(&orig_data, &purged_hex) && !contains(&orig_idx, &purged_hex),
        "purged hex-gram leaked in original_search shadow tables"
    );
    assert!(
        !contains(&mem_data, &purged_hex) && !contains(&mem_idx, &purged_hex),
        "purged hex-gram leaked in memory_search shadow tables"
    );
    assert!(
        !contains(&orig_data, &hidden_hex) && !contains(&orig_idx, &hidden_hex),
        "hidden hex-gram leaked in original_search shadow tables"
    );
    assert!(
        contains(&orig_data, &kept_hex),
        "kept entry must remain present in original_search_data"
    );
    let kept_matches: i64 = ledger.read(|db| {
        let expr = lexical::query_expression(kept_char, true);
        Ok(db.query_row(
            "SELECT count(*) FROM original_search WHERE original_search MATCH ?1",
            [&expr],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(kept_matches, 1);
    Ok(())
}

#[test]
fn purge_retries_wal_cleanup_after_a_reader_releases_its_snapshot() -> Result<()> {
    check_blocked_purge(false)
}

#[test]
fn pooled_purge_retries_wal_cleanup_after_a_reader_releases_its_snapshot() -> Result<()> {
    check_blocked_purge(true)
}

fn check_blocked_purge(pooled: bool) -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().join("blocked-purge");
    let ledger = Ledger::create(&root)?;
    if pooled {
        ledger.enable_pool(1)?;
    }
    let token = ledger.pair("entry", &["capture"])?;
    let marker = "SYNTHETIC-PURGE-791";
    let event = serde_json::json!({
        "session": "s", "source": "one", "role": "user", "text": marker
    });
    let reader = rusqlite::Connection::open(root.join(DATABASE))?;
    reader.execute_batch("PRAGMA query_only=ON; SELECT count(*) FROM evidence;")?;
    let receipt = ledger.capture(&token, &event)?;
    let key = receipt["id"].as_str().unwrap();
    reader.execute_batch("BEGIN;")?;
    let read_body = || {
        reader.query_row("SELECT body FROM evidence WHERE id=?", [key], |r| {
            r.get::<_, String>(0)
        })
    };
    assert_eq!(read_body()?, marker);
    let wal = root.join(format!("{DATABASE}-wal"));
    let contains_marker =
        |bytes: &[u8]| bytes.windows(marker.len()).any(|w| w == marker.as_bytes());
    assert!(contains_marker(&fs::read(&wal)?));

    assert_eq!(
        ledger.hide(key, true).unwrap_err().0,
        "purge_checkpoint_pending"
    );
    assert_eq!(read_body()?, marker);
    assert!(contains_marker(&fs::read(&wal)?));
    assert_eq!(
        ledger.capture(&token, &event).unwrap_err().0,
        "source_deleted"
    );
    reader.execute_batch("COMMIT;")?;

    // Re-open so the retry must recover from the committed purge record alone.
    drop(ledger);
    let retry = Ledger::open(&root)?;
    if pooled {
        retry.enable_pool(1)?;
    }
    assert_eq!(retry.hide("unrelated", true).unwrap_err().0, "not_found");
    retry.hide(key, true)?;
    assert_eq!(fs::metadata(&wal)?.len(), 0);
    assert!(!contains_marker(&fs::read(root.join(DATABASE))?));
    retry.hide(key, true)?;
    retry.read(|db| {
        let counts: (i64, i64, i64) = db.query_row(
            "SELECT (SELECT count(*) FROM evidence),
                    (SELECT count(*) FROM purged_sources),
                    (SELECT count(*) FROM controls WHERE kind='purge' AND target=?)",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(counts, (0, 1, 1));
        Ok(())
    })
}

#[test]
fn pooled_purge_truncates_wal_scrubs_disk_bytes_and_removes_ann_temp_files() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().join("pooled-purge-wal");
    let created = Ledger::create(&root)?;
    let token = created.pair("entry", &["capture"])?;
    let pooled = Ledger::open_pooled(&root, 4)?;
    let secret_marker = "PURGEWALMARKER779";
    let purged_char = "龙";
    let kept_marker = "KEPTWALMARKER551";

    let ev_purge = pooled.capture(
        &token,
        &serde_json::json!({
            "session": "s",
            "source": "u1",
            "role": "user",
            "text": format!("敏感原文 {secret_marker} {purged_char}")
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    pooled.capture(
        &token,
        &serde_json::json!({
            "session": "s",
            "source": "u2",
            "role": "user",
            "text": format!("保留原文 {kept_marker} 竹")
        }),
    )?;
    // Warm up a pooled reader connection so both reader and writer handles stay open.
    let before_count: i64 =
        pooled.read(|db| Ok(db.query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))?))?;
    assert_eq!(before_count, 2);

    // Simulate a crash-orphaned vector temp file alongside an index file.
    let orphan_tmp = root.join(".ann-deadbeef.tmp");
    let ann_index = root.join(format!("ann-{}.usearch", "a".repeat(64)));
    let keep_other = root.join("other-note.tmp");
    std::fs::write(&orphan_tmp, b"orphaned quantized vector bytes")?;
    std::fs::write(&ann_index, b"old index bytes")?;
    std::fs::write(&keep_other, b"unrelated file")?;

    // Purge while pooled connections remain open.
    pooled.hide(&ev_purge, true)?;

    assert!(!orphan_tmp.exists(), "purge must unlink .ann-*.tmp orphans");
    assert!(!ann_index.exists(), "purge must unlink ann-*.usearch files");
    assert!(keep_other.exists(), "purge must not remove unrelated files");

    let db_bytes = std::fs::read(root.join(DATABASE))?;
    let wal_path = root.join("evernook.sqlite3-wal");
    let wal_bytes = if wal_path.exists() {
        std::fs::read(&wal_path)?
    } else {
        Vec::new()
    };
    let contains = |haystack: &[u8], needle: &[u8]| -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    };
    let purged_hex: Vec<u8> = purged_char
        .as_bytes()
        .iter()
        .flat_map(|b| format!("{b:02x}").into_bytes())
        .skip(2)
        .collect();

    assert_eq!(
        wal_bytes.len(),
        0,
        "pooled purge must checkpoint and truncate -wal to 0 bytes"
    );
    assert!(
        !contains(&db_bytes, secret_marker.as_bytes()),
        "purged plaintext marker leaked in main SQLite DB file"
    );
    assert!(
        !contains(&db_bytes, &purged_hex),
        "purged FTS hex-gram leaked in main SQLite DB file"
    );
    assert!(
        contains(&db_bytes, kept_marker.as_bytes()),
        "kept marker must remain in main SQLite DB file"
    );
    pooled.close_pool();
    Ok(())
}
