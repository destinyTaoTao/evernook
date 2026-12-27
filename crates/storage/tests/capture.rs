use evernook_storage::*;
use serde_json::{Value, json};
use tempfile::TempDir;

fn setup() -> Result<(TempDir, Ledger, String)> {
    let temp = TempDir::new()?;
    let ledger = Ledger::create(temp.path().join("store"))?;
    let token = ledger.pair("writer", &["capture"])?;
    Ok((temp, ledger, token))
}
fn event() -> Value {
    json!({"session":"a","source":"e","text":"合成样本，海盐蓝。","role":"user","occurred_at":"2026-01-01T01:30:00+08:00"})
}

#[test]
fn reopening_restores_the_user_time_index_without_changing_evidence_or_pairings() -> Result<()> {
    let (_d, ledger, token) = setup()?;
    let reader = ledger.pair("read", &["recall"])?;
    let first = ledger.capture(&token, &event())?;
    let reference = json!({"evidence":first["id"]});
    let original = ledger.rpc(&reader, "evidence", &reference)?;
    let generation = |book: &Ledger| {
        book.read(|db| {
            Ok(db.query_row("SELECT key FROM catalog_generation", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })?)
        })
    };
    let before = generation(&ledger)?;
    ledger.write(|db| Ok(db.execute_batch("DROP INDEX IF EXISTS evidence_user_occurred")?))?;
    let upgraded = Ledger::open(&ledger.root)?;
    assert_eq!(upgraded.identity, ledger.identity);
    assert_eq!(generation(&upgraded)?, before);
    assert_eq!(upgraded.rpc(&reader, "evidence", &reference)?, original);
    assert_eq!(upgraded.capture(&token, &event())?["created"], false);
    upgraded.read(|db| {
        assert!(
            db.prepare(
                "SELECT 1 FROM pragma_index_list('evidence')
             WHERE name='evidence_user_occurred' AND partial=1",
            )?
            .exists([])?
        );
        Ok(())
    })
}

#[test]
fn receipt_conflict_time_and_privacy_are_preserved() -> Result<()> {
    let (_d, ledger, token) = setup()?;
    let e = event();
    let first = ledger.capture(&token, &e)?;
    let second = ledger.capture(&token, &e)?;
    assert_eq!(first["created"], true);
    assert_eq!(second["created"], false);
    assert_eq!(first["id"], second["id"]);
    assert_eq!(first["normal_visible"], true);
    let mut changed = e.clone();
    changed["text"] = json!("另一条");
    assert_eq!(
        ledger.capture(&token, &changed).unwrap_err().0,
        "source_conflict"
    );
    let reference = json!({"evidence":first["id"]});
    assert_eq!(
        ledger.rpc(&token, "evidence", &reference).unwrap_err().0,
        "permission_denied"
    );
    let read = ledger.pair("read", &["recall"])?;
    let original = ledger.rpc(&read, "evidence", &reference)?;
    assert_eq!(original["occurred"], "2025-12-31T17:30:00.000000+00:00");
    let local = ledger.read(|db| {
        Ok(
            db.query_row("SELECT local_at FROM evidence_clock", [], |r| {
                r.get::<_, String>(0)
            })?,
        )
    })?;
    assert_eq!(local, e["occurred_at"]);
    let mut private = e.clone();
    private["source"] = json!("p");
    private["privacy"] = json!(1);
    let saved = ledger.capture(&token, &private)?;
    assert_eq!(saved["normal_visible"], false);
    let key = json!({"evidence":saved["id"]});
    assert_eq!(
        ledger.rpc(&read, "evidence", &key).unwrap_err().0,
        "not_found"
    );
    let private = ledger.pair("private-reader", &["recall", "private"])?;
    assert_eq!(ledger.rpc(&private, "evidence", &key)?["text"], e["text"]);
    Ok(())
}
#[test]
fn paired_turn_all_or_none_no_resurrection() -> Result<()> {
    let (_d, ledger, t) = setup()?;
    let e = json!({"session":"a","turn":"t.01","user":"选蓝色","assistant":"已标记为蓝色","queued_at":"2026-03-01T00:00:01+08:00"});
    let mut bad = e.clone();
    bad["assistant"] = json!("password=placeholder");
    assert_eq!(
        ledger.rpc(&t, "capture.turn", &bad).unwrap_err().0,
        "sensitive_turn"
    );
    let first = ledger.rpc(&t, "capture.turn", &e)?;
    let mut retry = e.clone();
    retry["queued_at"] = json!("2026-03-01T00:00:02+08:00");
    assert_eq!(ledger.rpc(&t, "capture.turn", &retry)?["created"], false);
    let user = first["ids"]["user"].as_str().unwrap();
    let other = first["ids"]["assistant"].as_str().unwrap();
    assert_eq!(
        ledger.read(|db| turn_partner(db, user, false))?.as_deref(),
        Some(other)
    );
    assert!(ledger.hide_turn(user, "wrong").is_err());
    ledger.hide_turn(user, other)?;
    assert!(ledger.read(|db| turn_partner(db, user, true))?.is_none());
    ledger.hide(user, true)?;
    assert_eq!(
        ledger.rpc(&t, "capture.turn", &e).unwrap_err().0,
        "source_deleted"
    );
    Ok(())
}
#[test]
fn idempotent_concurrent_durable_append_and_hidden_replay() -> Result<()> {
    let (_d, ledger, t) = setup()?;
    let mut results: Vec<Value> = std::thread::scope(|scope| {
        let handles = (0..12)
            .map(|_| scope.spawn(|| ledger.capture(&t, &event())))
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Result<_>>()
    })?;
    assert_eq!(results.iter().filter(|v| v["created"] == true).count(), 1);
    let first = results.remove(0);
    assert!(results.iter().all(|v| v["id"] == first["id"]));
    ledger.hide(first["id"].as_str().unwrap(), false)?;
    let again = Ledger::open(&ledger.root)?.capture(&t, &event())?;
    assert_eq!(again["normal_visible"], false);
    assert_eq!(again["created"], false);
    Ok(())
}

#[test]
fn stream_prefix_stays_with_caller_and_replay_respects_visibility() -> Result<()> {
    let (_d, ledger, t) = setup()?;
    let first = json!({"session":"s","source":"a","part":0,"text":"输出：api","final":false});
    assert_eq!(ledger.rpc(&t, "stream.append", &first)?, "输出：");
    let ledger = Ledger::open(&ledger.root)?;
    assert_eq!(ledger.rpc(&t, "stream.append", &first)?, "输出：");
    let mut next = json!({"session":"s","source":"a","part":1,"text":" key: placeholder"});
    assert_eq!(
        ledger.rpc(&t, "stream.append", &next).unwrap_err().0,
        "stream_order"
    );
    next["carry"] = json!("api");
    assert_eq!(
        ledger.rpc(&t, "stream.append", &next).unwrap_err().0,
        "secret_stream_rejected"
    );
    let key = json!({"session":"s","source":"a"});
    assert_eq!(ledger.rpc(&t, "stream.read", &key)?, json!(["输出："]));
    next["text"] = json!(" 文档");
    assert_eq!(ledger.rpc(&t, "stream.append", &next)?, "api 文档");
    let mut e =
        json!({"session":"s","source":"a","role":"assistant","stream":true,"text":"输出：api"});
    assert_eq!(ledger.capture(&t, &e).unwrap_err().0, "stream_conflict");
    e["text"] = json!("输出：api 文档");
    let written = ledger.rpc(&t, "capture", &e)?;
    assert_eq!(written.as_object().unwrap().len(), 2);
    assert_eq!(
        ledger.rpc(&t, "capture.receipt", &key)?["id"],
        written["id"]
    );
    ledger.hide(written["id"].as_str().unwrap(), false)?;
    for op in ["stream.read", "capture.receipt"] {
        assert_eq!(ledger.rpc(&t, op, &key).unwrap_err().0, "not_found");
    }
    Ok(())
}

#[test]
fn sensitive_writes_fail_closed_before_vault_and_bad_inputs_are_atomic() -> Result<()> {
    let (_d, ledger, t) = setup()?;
    let mut e = event();
    for v in [json!(true), json!(-1), json!(3), json!("1")] {
        e["privacy"] = v;
        assert_eq!(ledger.capture(&t, &e).unwrap_err().0, "invalid_privacy");
    }
    e["privacy"] = json!(0);
    e["text"] = json!("password=demo-placeholder");
    assert_eq!(ledger.capture(&t, &e).unwrap_err().0, "vault_unavailable");
    e["proposal"] = json!("item");
    e["approve"] = json!(true);
    assert_eq!(
        ledger.capture(&t, &e).unwrap_err().0,
        "invalid_confirmation"
    );
    ledger.read(|db| {
        for table in [
            "evidence",
            "jobs",
            "original_search",
            "approval_intents",
            "catalog_changes",
        ] {
            assert_eq!(
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
        }
        Ok(())
    })
}

#[test]
fn a_capture_identity_cannot_pin_another_writer_or_a_control_receipt() -> Result<()> {
    let (_d, ledger, t) = setup()?;
    let other = ledger.pair("other", &["capture"])?;
    let first = ledger.capture(&t, &event())?;
    let key = json!({"evidence":first["id"]});
    assert_eq!(ledger.rpc(&other, "pin", &key).unwrap_err().0, "not_found");
    ledger.rpc(&t, "pin", &key)?;
    ledger.rpc(&t, "pin", &key)?;
    ledger.hide(first["id"].as_str().unwrap(), false)?;
    assert_eq!(ledger.rpc(&t, "pin", &key).unwrap_err().0, "not_found");
    let control=ledger.capture(&t,&json!({"session":"s","source":"ack","role":"user","text":"收到","proposal":"proposal","approve":true}))?;
    assert_eq!(
        ledger
            .rpc(&t, "pin", &json!({"evidence":control["id"]}))
            .unwrap_err()
            .0,
        "not_found"
    );
    Ok(())
}

#[test]
fn interrupted_writer_does_not_publish_uncommitted_changes() -> Result<()> {
    // Exit without SQLite destructors in the child. The parent reopens the WAL.
    if let Some(root) = std::env::var_os("EVERNOOK_SYNTHETIC_CRASH_TEST") {
        let ledger = Ledger::open(root)?;
        let token = std::env::var("EVERNOOK_SYNTHETIC_WRITER").unwrap();
        let receipt = ledger.capture(&token, &event())?;
        return ledger.write(|db| {
            suppress(db, receipt["id"].as_str().unwrap())?;
            std::process::exit(73)
        });
    }
    let (_d, ledger, t) = setup()?;
    let status = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "interrupted_writer_does_not_publish_uncommitted_changes",
        ])
        .env("EVERNOOK_SYNTHETIC_CRASH_TEST", &ledger.root)
        .env("EVERNOOK_SYNTHETIC_WRITER", &t)
        .status()?;
    assert_eq!(status.code(), Some(73));
    let opened = Ledger::open(&ledger.root)?;
    let receipt = opened.capture(&t, &event())?;
    assert_eq!(receipt["created"], false);
    assert_eq!(receipt["normal_visible"], true);
    opened.read(|db| {
        assert_eq!(
            db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
            "ok"
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM controls", [], |r| r.get::<_, i64>(0))?,
            0
        );
        Ok(())
    })
}
