//! Only synthetic data in a fresh, explicitly selected trial directory.
use chrono::{Days, Local};
use evernook_storage::{Ledger, now};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[test]
fn trial_help_does_not_initialize_a_profile() {
    let d = tempfile::tempdir().unwrap();
    for args in [["setup", "-h"], ["capture", "--help"], ["web", "-h"]] {
        let reply = Command::new(env!("CARGO_BIN_EXE_evernook-trial"))
            .args(args)
            .current_dir(d.path())
            .env_remove("EVERNOOK_TOKEN")
            .output()
            .unwrap();
        assert!(reply.status.success());
        assert!(
            String::from_utf8(reply.stdout)
                .unwrap()
                .contains(&format!("evernook-trial {}", args[0]))
        );
        assert_eq!(d.path().read_dir().unwrap().count(), 0);
    }
}

fn invoke(root: &Path, op: &str, more: &[&str], body: &Value) -> Result<Value, String> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_evernook-trial"));
    cmd.arg(op)
        .arg(root)
        .args(more)
        .env_remove("EVERNOOK_TOKEN")
        .env_remove("EVERNOOK_MANEKI_TOKEN_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    if !body.is_null() {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
    }
    let reply = child.wait_with_output().unwrap();
    if !reply.status.success() {
        assert!(reply.stdout.is_empty());
        return Err(String::from_utf8(reply.stderr).unwrap().trim().to_string());
    }
    Ok(serde_json::from_slice(&reply.stdout).expect("expected a single JSON receipt"))
}
fn call(root: &Path, op: &str) -> Value {
    invoke(root, op, &[], &Value::Null).unwrap()
}
fn token(root: &Path, scope: &str) -> PathBuf {
    root.join(format!("memory/trial-web-{scope}.token"))
}
fn capture(book: &Ledger, token: &str, source: &str, role: &str, privacy: i64) -> String {
    let event = json!({"session":"demo","source":source,"role":role,"privacy":privacy,
        "occurred_at":"2021-01-01T00:00:00Z","text":"synthetic review data"});
    book.capture(token.trim(), &event).unwrap()["id"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn setup_is_explicit_idempotent_and_does_not_repair_a_changed_pair_during_read() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("独立 核对");
    assert!(invoke(&root, "days", &[], &Value::Null).is_err());
    assert!(!root.exists());
    let first = call(&root, "setup");
    assert!(root.join("trial-host/workspace").is_dir());
    let capture = token(&root, "capture");
    let original = fs::read(&capture).unwrap();
    assert!(!original.is_empty());
    assert_eq!(first, call(&root, "setup"));
    assert_eq!(original, fs::read(&capture).unwrap());
    fs::write(&capture, []).unwrap();
    assert!(invoke(&root, "days", &[], &Value::Null).is_err());
    assert!(fs::read(&capture).unwrap().is_empty());
    call(&root, "setup");
    assert!(!fs::read(&capture).unwrap().is_empty());
    fs::write(&capture, fs::read(token(&root, "recall")).unwrap()).unwrap();
    assert!(invoke(&root, "days", &[], &Value::Null).is_err());
    assert!(invoke(&root, "setup", &[], &Value::Null).is_err());
}

#[test]
fn only_visible_normal_users_fix_the_window_and_saved_values_need_their_original_revision() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("trial");
    call(&root, "setup");
    let book = Ledger::open(root.join("memory")).unwrap();
    let writer = fs::read_to_string(token(&root, "capture")).unwrap();
    let foreign = book.pair("someone", &["capture"]).unwrap();
    capture(&book, &foreign, "other", "user", 0);
    capture(&book, &writer, "private", "user", 1);
    let withdrawn = capture(&book, &writer, "hide", "user", 0);
    book.hide(&withdrawn, false).unwrap();
    assert_eq!(call(&root, "days")["days"], json!([]));
    let today = Local::now().date_naive();
    let user = capture(&book, &writer, "visible", "user", 0);
    assert_eq!(user, capture(&book, &writer, "visible", "user", 0));
    capture(&book, &writer, "answer", "assistant", 0);
    let rows = call(&root, "days");
    assert_eq!(rows["days"].as_array().unwrap().len(), 14);
    assert_eq!(rows["days"][0]["day"], today.to_string());
    assert_eq!(rows["days"][13]["day"], (today + Days::new(13)).to_string());
    assert_eq!(rows["days"][0]["activity"], json!({"user":1,"assistant":1}));
    let date = today.to_string();
    let save = |rev, fields| invoke(&root, "save", &[&date, "--revision", rev], &fields);
    let initial = json!({"asked":0,"correct":0,"paired":"通过"});
    assert_eq!(save("0", initial.clone()).unwrap()["revision"], 1);
    assert_eq!(
        save("0", json!({"asked":1,"correct":1})).unwrap_err(),
        "review_conflict"
    );
    assert!(
        invoke(
            &root,
            "save",
            &[&(today + Days::new(1)).to_string(), "--revision", "0"],
            &initial
        )
        .is_err()
    );
    for invalid in [
        json!({}),
        json!({"asked":2}),
        json!({"asked":1,"correct":2}),
        json!({"asked":false,"correct":0}),
        json!({"missed":1}),
        json!({"wrong":-1}),
        json!({"duplicates":10000}),
        json!({"replay":"notes"}),
        json!({"unknown":"synthetic"}),
    ] {
        assert!(save("1", invalid).is_err());
    }
    book.hide(&user, false).unwrap();
    let report = call(&root, "days");
    assert_eq!(report["days"][0]["day"], date);
    assert_eq!(report["days"][0]["activity"], json!({"assistant":1}));
    assert_eq!(report["days"][0]["values"], initial);
    assert_eq!(report["days"][1]["values"], json!({}));
    assert_eq!(report["summary"]["totals"]["asked"], 0);
    assert!(report["summary"]["accuracy"].is_null());
    assert_eq!(
        save("1", json!({"asked":3,"correct":2})).unwrap()["revision"],
        2
    );
    let diary = fs::read(root.join("trial-checks/daily.sqlite3")).unwrap();
    assert!(!diary.windows(b"synthetic".len()).any(|s| s == b"synthetic"));
    assert!(!report.to_string().contains("synthetic"));
    assert!(!report.to_string().contains(writer.trim()));
}

#[test]
fn attempts_are_distinct_and_mixed_or_purged_inputs_never_claim_outputs() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("trial");
    call(&root, "setup");
    let book = Ledger::open(root.join("memory")).unwrap();
    let writer = fs::read_to_string(token(&root, "capture")).unwrap();
    let user = capture(&book, &writer, "q", "user", 0);
    let answer = capture(&book, &writer, "a", "assistant", 0);
    let private = capture(&book, &writer, "p", "user", 1);
    let foreign = capture(
        &book,
        &book.pair("another", &["capture"]).unwrap(),
        "u",
        "user",
        0,
    );
    book.write(|db|{
        let at=now();
        db.execute("INSERT INTO jobs(id,kind,due,cutoff,lease,lease_until) VALUES('job','micro',?1,?1,'live','2999-01-01')",[&at])?;
        for (state,items,n,bad) in [
            ("completed",vec![&user,&answer],0,0),
            ("completed",vec![&user],0,3),
            ("partial",vec![&user],1,0),
            ("retry",vec![&user],0,0),
            ("live",vec![&user],0,0),
            ("old",vec![&user],0,0),
            ("completed",vec![&user,&private],3,0),
            ("completed",vec![&user,&foreign],2,0),
            ("completed",vec![&private],8,0),
        ]{
            db.execute("INSERT INTO run_attempts(job,lease,started) VALUES('job',?,?)",[state,&at])?;
            let id=db.last_insert_rowid();
            for input in items{db.execute("INSERT INTO run_inputs VALUES(?,?)",rusqlite::params![id,input])?;}
            if !matches!(state,"live"|"old"){
                db.execute("INSERT INTO run_results VALUES(?,?,?,?,?,0,NULL,NULL)",rusqlite::params![id,state,at,n,bad])?;
            }
        }
        Ok(())
    }).unwrap();
    let counts = || call(&root, "days")["days"][0]["activity"].clone();
    let report = counts();
    for (key, n) in [
        ("micro", 8),
        ("micro_done", 4),
        ("micro_partial", 1),
        ("micro_running", 1),
        ("micro_interrupted", 1),
        ("micro_retry", 1),
        ("micro_rejected", 3),
        ("micro_accepted", 1),
        ("micro_empty", 1),
        ("micro_unattributed", 2),
    ] {
        assert_eq!(report[key], n, "{key}: {report}");
    }
    book.hide(&answer, false).unwrap();
    assert_eq!(counts()["micro_unattributed"], 3);
    book.hide(&private, true).unwrap();
    assert_eq!(counts()["micro_unattributed"], 6);
    assert!(counts()["micro_accepted"].is_null());
}

#[test]
fn totals_are_weighted_by_questions_and_corrupt_saved_values_cannot_reset_the_period() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("trial");
    call(&root, "setup");
    let book = Ledger::open(root.join("memory")).unwrap();
    let writer = fs::read_to_string(token(&root, "capture")).unwrap();
    capture(&book, &writer, "q", "user", 0);
    call(&root, "days");
    let today = Local::now().date_naive();
    let start = today - Days::new(13);
    let db = rusqlite::Connection::open(root.join("trial-checks/daily.sqlite3")).unwrap();
    db.execute("UPDATE trial SET start=?", [start.to_string()])
        .unwrap();
    for (n, asked, correct) in [(0, 0, 0), (2, 3, 2), (13, 7, 7)] {
        let fields = json!({"asked":asked,"correct":correct,"source":"通过"});
        invoke(
            &root,
            "save",
            &[&(start + Days::new(n)).to_string(), "--revision", "0"],
            &fields,
        )
        .unwrap();
    }
    let summary = call(&root, "days")["summary"].clone();
    assert_eq!(summary["totals"], json!({"asked":10,"correct":9}));
    assert_eq!(summary["recorded_days"]["asked"], 3);
    assert_eq!(summary["checks"]["source"]["通过"], 3);
    assert_eq!(summary["accuracy"], 0.9);
    db.execute(
        "UPDATE reviews SET values_json=NULL WHERE day=?",
        [start.to_string()],
    )
    .unwrap();
    assert!(invoke(&root, "days", &[], &Value::Null).is_err());
    assert_eq!(
        db.query_row("SELECT start FROM trial", [], |r| r.get::<_, String>(0))
            .unwrap(),
        start.to_string()
    );
    db.execute("UPDATE trial SET ledger='different'", [])
        .unwrap();
    assert_eq!(
        invoke(&root, "days", &[], &Value::Null).unwrap_err(),
        "trial_ledger_changed"
    );
}
