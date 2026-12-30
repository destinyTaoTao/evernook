//! Exercise profile loading and staging on real private files in a temporary
//! ledger. UserPromptSubmit only stages a prompt and never calls a service.
#![cfg(any(windows, target_os = "macos"))]
#[path = "../../storage/tests/support/native_acl.rs"]
mod native_acl;

use evernook_host::{Agent, connect};
use evernook_storage::{Ledger, Result};
use native_acl::rejects_extra_acl;
use serde_json::json;
use std::path::Path;

#[test]
fn profile_rejects_extra_readers_even_when_capture_is_off() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("合成配对"))?;
    let config = connect(&ledger, "generic", None, 18765, "off")?;
    let profile = Path::new(config["profile"].as_str().unwrap());
    for path in [
        profile.to_owned(),
        profile.join("profile.json"),
        profile.join("recall.token"),
    ] {
        rejects_extra_acl(&temp, &path, || Agent::open(profile).map(drop))?;
    }
    assert!(!profile.join("outbox.sqlite3").exists());
    Ok(())
}

#[test]
fn agent_checks_queue_permissions_on_load_and_again_before_staging() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let name = if cfg!(windows) {
        "合成 账本"
    } else {
        "合成 ' $name 账本"
    };
    let ledger = Ledger::create(temp.path().join(name))?;
    let config = connect(&ledger, "codex", None, 18765, "normal")?;
    let profile = Path::new(config["profile"].as_str().unwrap());
    let open = || Agent::open(profile).map(drop);
    let agent = Agent::open(profile)?;
    let queue = profile.join("outbox.sqlite3");
    assert!(!queue.exists());
    let prompt = json!({"hook_event_name":"UserPromptSubmit","session_id":"test",
        "turn_id":"one","prompt":"合成纸样"});
    let stage = || agent.hook(&prompt).map(drop);
    stage()?;
    for name in [
        "capture.json",
        "capture.token",
        "recall.token",
        "profile.json",
        "outbox.sqlite3",
    ] {
        let path = profile.join(name);
        rejects_extra_acl(&temp, &path, open)?;
        #[cfg(target_os = "macos")]
        {
            use std::{fs, os::unix::fs::PermissionsExt};
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
            assert_eq!(open(), Err("unsafe_runtime_permissions".into()));
            assert_eq!(path.metadata()?.permissions().mode() & 0o7777, 0o640);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            open()?;
        }
    }
    rejects_extra_acl(&temp, &queue, stage)?;
    let db = rusqlite::Connection::open(&queue)?;
    let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    assert!(mode.eq_ignore_ascii_case("wal"));
    db.execute_batch("BEGIN IMMEDIATE; UPDATE turns SET staged=staged+1")?;
    for name in ["outbox.sqlite3-wal", "outbox.sqlite3-shm"] {
        let path = profile.join(name);
        rejects_extra_acl(&temp, &path, open)?;
    }
    db.execute_batch("ROLLBACK")?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0))?,
        1
    );
    db.execute_batch(
        "PRAGMA journal_mode=DELETE; BEGIN IMMEDIATE; UPDATE turns SET staged=staged+1",
    )?;
    rejects_extra_acl(&temp, &profile.join("outbox.sqlite3-journal"), open)?;
    db.execute_batch("ROLLBACK")?;
    drop(db);
    #[cfg(target_os = "macos")]
    {
        use std::{fs, os::unix::fs::symlink};
        let token = profile.join("recall.token");
        let saved = profile.join("saved");
        fs::rename(&token, &saved)?;
        symlink(saved, token)?;
        assert!(open().unwrap_err().0.starts_with("unsafe_runtime"));
    }
    Ok(())
}
