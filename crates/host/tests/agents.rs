use evernook_host::{Agent, connect, profiles, serve};
use evernook_storage::{Ledger, authorize};
use serde_json::json;
use std::{fs, path::Path};

#[test]
fn interrupted_or_rejected_questions_never_attach_to_a_later_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("hooks")).unwrap();
    let sink = ledger.clone();
    let server = serve(&ledger, 0, move |token, op, _| {
        let scope = match op {
            "memory_map" => "recall",
            "capture.receipt" => "capture",
            _ => return Err("unexpected_write".into()),
        };
        sink.read(|db| authorize(db, token, scope))?;
        Ok(json!({}))
    })
    .unwrap();
    for (host, field, cancel) in [
        ("codex", "turn_id", "Interrupt"),
        ("claude", "prompt_id", "StopFailure"),
    ] {
        let config = connect(&ledger, host, None, server.port(), "normal").unwrap();
        let agent = Agent::open(Path::new(config["profile"].as_str().unwrap())).unwrap();
        let question = json!({"session_id":"a",field:"7","hook_event_name":"UserPromptSubmit","prompt":"合成问题","transcript_path":"do-not-read","tool_response":"ignore"});
        let stop = json!({"session_id":"a",field:"7","hook_event_name":"Stop","last_assistant_message":"合成回答"});
        agent.hook(&question).unwrap();
        agent.hook(&question).unwrap();
        let mut sub = stop.clone();
        sub["agent_id"] = json!("child");
        agent.hook(&sub).unwrap();
        assert_eq!(agent.status().unwrap()["pending"], 1);
        agent
            .hook(&json!({"session_id":"a",field:"7","hook_event_name":cancel}))
            .unwrap();
        agent.hook(&stop).unwrap();
        agent.hook(&question).unwrap();
        let mut conflict = question.clone();
        conflict["prompt"] = json!("冲突问题");
        assert_eq!(agent.hook(&conflict).unwrap_err().0, "source_conflict");
        agent.hook(&stop).unwrap();
        agent.hook(&question).unwrap();
        let mut sensitive = stop.clone();
        sensitive["last_assistant_message"] = json!("密码：合成");
        assert_eq!(agent.hook(&sensitive).unwrap_err().0, "sensitive_turn");
        agent.hook(&stop).unwrap();
    }
    let rows = profiles(&ledger, server.port(), false, false).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    for row in rows.as_array().unwrap() {
        assert_eq!(row["pending"], 0);
        assert_eq!(row["ready"], 0);
        assert_eq!(row["recall"], "ok");
        assert_eq!(row["writer"], "ok");
    }
    let reader = connect(&ledger, "generic", None, server.port(), "off").unwrap();
    let profile = Path::new(reader["profile"].as_str().unwrap());
    let agent = Agent::open(profile).unwrap();
    assert_eq!(
        agent
            .submit(&json!({"session":"d","turn":"1","user":"u","assistant":"a"}))
            .unwrap_err()
            .0,
        "capture_not_enabled"
    );
    assert!(fs::metadata(profile.join("outbox.sqlite3")).is_err());
}

fn host(ledger: &Ledger, port: u16) -> evernook_host::Server {
    let storage = ledger.clone();
    serve(
        ledger,
        port,
        move |token, operation, args| match operation {
            "memory_map" => {
                storage.read(|db| authorize(db, token, "recall"))?;
                Ok(json!({}))
            }
            _ => storage.rpc(token, operation, args),
        },
    )
    .unwrap()
}

#[test]
fn replacing_only_a_retired_dsh_guard_keeps_the_pairing_and_queued_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("离线升级")).unwrap();
    let port = host(&ledger, 0).port();
    let config = connect(&ledger, "dsh", None, port, "private").unwrap();
    let folder = Path::new(config["profile"].as_str().unwrap());
    let turn = json!({"session":"fixture","turn":"1","user":"合成图纸","assistant":"已收到"});
    assert_eq!(
        Agent::open(folder).unwrap().submit(&turn).unwrap_err().0,
        "turn_queued:service_unavailable"
    );
    let keep = [
        "recall.token",
        "capture.token",
        "capture.json",
        "profile.json",
        "dsh.json",
        "dsh-trial.json",
        "outbox.sqlite3",
    ];
    let snapshot = || keep.map(|name| fs::read(folder.join(name)).unwrap());
    let before = snapshot();
    let guard = folder.join("dsh_trial_guard.mjs");
    let backup = folder.join("guard.previous");
    let different = "// Previous or user-edited guard";
    fs::write(&guard, different).unwrap();
    let reconnect = || connect(&ledger, "dsh", None, port, "");
    assert_eq!(reconnect().unwrap_err().0, "agent_profile_conflict");
    assert_eq!(fs::read_to_string(&guard).unwrap(), different);
    assert!(snapshot() == before);

    // Only the operator can decide to retire the old script.
    fs::rename(&guard, &backup).unwrap();
    assert_eq!(reconnect().unwrap(), config);
    assert_eq!(reconnect().unwrap(), config);
    assert_eq!(fs::read_to_string(backup).unwrap(), different);
    assert_eq!(
        fs::read_to_string(guard).unwrap(),
        evernook_host::DSH_TRIAL_GUARD
    );
    assert!(snapshot() == before);
    let _server = host(&ledger, port);
    let agent = Agent::open(folder).unwrap();
    assert_eq!(agent.flush().unwrap()["delivered"], 1);
    assert_eq!(agent.flush().unwrap()["delivered"], 0);
    assert_eq!(agent.submit(&turn).unwrap()["created"], false);
}

#[test]
fn encrypted_turn_survives_an_outage_and_preserves_privacy_and_deleted_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("重试")).unwrap();
    let port = host(&ledger, 0).port();
    let config = connect(&ledger, "generic", Some("local"), port, "private").unwrap();
    let folder = Path::new(config["profile"].as_str().unwrap());
    let agent = Agent::open(folder).unwrap();
    let turn =
        json!({"session":"paper","turn":"Q1","user":"合成纸样 XZ-123","assistant":"已收纸样"});
    assert_eq!(
        agent.submit(&turn).unwrap_err().0,
        "turn_queued:service_unavailable"
    );
    let offline_at = evernook_storage::now();
    let mut changed = turn.clone();
    changed["assistant"] = json!("different");
    assert_eq!(agent.submit(&changed).unwrap_err().0, "source_conflict");
    for item in fs::read_dir(folder).unwrap() {
        let contents = fs::read(item.unwrap().path()).unwrap();
        let raw = String::from_utf8_lossy(&contents);
        assert!(!raw.contains("XZ-123") && !raw.contains("已收纸样"));
    }
    drop(agent);
    let ledger = Ledger::open(&ledger.root).unwrap();
    let _server = host(&ledger, port);
    let report = profiles(&ledger, port, true, true).unwrap();
    assert_eq!(
        report,
        json!([{"entry":"local","delivered":1,"source_conflict":0,"source_deleted":0}])
    );
    let agent = Agent::open(folder).unwrap();
    assert_eq!(agent.flush().unwrap()["delivered"], 0);
    let receipt = agent.submit(&turn).unwrap();
    assert_eq!(receipt["created"], false);
    let public = ledger.pair("another-host", &["recall"]).unwrap();
    let local = ledger
        .pair("trusted-reader", &["recall", "private"])
        .unwrap();
    let reader = evernook_host::Client::new(port, &public).unwrap();
    for role in ["user", "assistant"] {
        let query = json!({"evidence":receipt["ids"][role]});
        assert!(reader.call("evidence", &query).is_err());
        let evidence = ledger.rpc(&local, "evidence", &query).unwrap();
        assert_eq!(evidence["privacy"], 1);
        assert_eq!(evidence["text"], turn[role]);
        assert!(evidence["occurred"].as_str().unwrap() <= offline_at.as_str());
        assert!(evidence["recorded"].as_str().unwrap() >= offline_at.as_str());
    }
    assert_eq!(agent.submit(&changed).unwrap_err().0, "source_conflict");
    ledger
        .hide(receipt["ids"]["user"].as_str().unwrap(), false)
        .unwrap();
    assert_eq!(agent.submit(&turn).unwrap()["created"], false);
    ledger
        .hide(receipt["ids"]["assistant"].as_str().unwrap(), true)
        .unwrap();
    assert_eq!(agent.submit(&turn).unwrap_err().0, "source_deleted");
    assert_eq!(agent.status().unwrap()["ready"], 0);
}

#[test]
fn pre_compact_retries_completed_turns_without_touching_a_staged_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("compact")).unwrap();
    let offline = serve(&ledger, 0, |_, _, _| Err("service_unavailable".into())).unwrap();
    let port = offline.port();
    let config = connect(&ledger, "claude", None, port, "normal").unwrap();
    let folder = Path::new(config["profile"].as_str().unwrap());
    let agent = Agent::open(folder).unwrap();
    let event = |name: &str, id: &str| {
        json!({"session_id":"s","prompt_id":id,"hook_event_name":name,
            "prompt":format!("合成问题 {id}"),"last_assistant_message":format!("合成回答 {id}")})
    };
    let compact = json!({"session_id":"s","hook_event_name":"PreCompact","trigger":"auto",
        "custom_instructions":null,"transcript_path":"do-not-read"});
    // Before any turn is staged, PreCompact is a no-op and does not create an outbox.
    assert_eq!(agent.hook(&compact).unwrap(), json!({}));
    assert!(!folder.join("outbox.sqlite3").exists());
    let counts = |agent: &Agent| {
        let status = agent.status().unwrap();
        (status["pending"].clone(), status["ready"].clone())
    };
    agent.hook(&event("UserPromptSubmit", "1")).unwrap();
    assert_eq!(
        agent.hook(&event("Stop", "1")).unwrap_err().0,
        "turn_queued:service_unavailable"
    );
    agent.hook(&event("UserPromptSubmit", "2")).unwrap();
    // An unreachable service never blocks compaction and keeps the queue.
    assert_eq!(agent.hook(&compact).unwrap(), json!({}));
    assert_eq!(counts(&agent), (json!(1), json!(1)));
    drop(offline);
    let _server = host(&ledger, port);
    assert_eq!(agent.hook(&compact).unwrap(), json!({}));
    assert_eq!(counts(&agent), (json!(1), json!(0)));
    agent.hook(&event("Stop", "2")).unwrap();
    assert_eq!(counts(&agent), (json!(0), json!(0)));
    // When PreCompact also supplies a prompt_id + reply, it finalizes and delivers that turn.
    agent.hook(&event("UserPromptSubmit", "3")).unwrap();
    assert_eq!(agent.hook(&event("PreCompact", "3")).unwrap(), json!({}));
    assert_eq!(counts(&agent), (json!(0), json!(0)));
    assert_eq!(agent.flush().unwrap()["delivered"], 0);
    // Regression (#73): a rejected current-turn reply during PreCompact (e.g.
    // sensitive_turn or source_conflict) must still flush unrelated ready turns
    // and must not fail/block compaction.
    drop(_server);
    let offline2 = serve(&ledger, port, |_, _, _| Err("service_unavailable".into())).unwrap();
    agent.hook(&event("UserPromptSubmit", "4")).unwrap();
    assert_eq!(
        agent.hook(&event("Stop", "4")).unwrap_err().0,
        "turn_queued:service_unavailable"
    );
    agent.hook(&event("UserPromptSubmit", "5")).unwrap();
    assert_eq!(counts(&agent), (json!(1), json!(1)));
    drop(offline2);
    let _server2 = host(&ledger, port);
    let mut sensitive_compact = event("PreCompact", "5");
    sensitive_compact["last_assistant_message"] = json!("密码：合成");
    assert_eq!(agent.hook(&sensitive_compact).unwrap(), json!({}));
    assert_eq!(counts(&agent), (json!(0), json!(0)));
    assert_eq!(agent.flush().unwrap()["delivered"], 0);
    // Same guarantee when PreCompact collides with an already-queued turn (source_conflict).
    drop(_server2);
    let offline3 = serve(&ledger, port, |_, _, _| Err("service_unavailable".into())).unwrap();
    agent.hook(&event("UserPromptSubmit", "6")).unwrap();
    assert_eq!(
        agent.hook(&event("Stop", "6")).unwrap_err().0,
        "turn_queued:service_unavailable"
    );
    drop(offline3);
    let _server3 = host(&ledger, port);
    let mut conflict_compact = event("PreCompact", "6");
    conflict_compact["last_assistant_message"] = json!("不同回答");
    assert_eq!(agent.hook(&conflict_compact).unwrap(), json!({}));
    assert_eq!(counts(&agent), (json!(0), json!(0)));
    assert_eq!(agent.flush().unwrap()["delivered"], 0);
    let mut sub = compact.clone();
    sub["agent_id"] = json!("child");
    assert_eq!(agent.hook(&sub).unwrap(), json!({}));
    let reader = connect(&ledger, "claude", Some("reader"), port, "off").unwrap();
    let reader = Agent::open(Path::new(reader["profile"].as_str().unwrap())).unwrap();
    assert_eq!(reader.hook(&compact).unwrap_err().0, "capture_not_enabled");
}

#[test]
fn a_damaged_queue_entry_is_retained_without_blocking_other_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("queued")).unwrap();
    let offline = serve(&ledger, 0, |_, _, _| Err("service_unavailable".into())).unwrap();
    let port = offline.port();
    let config = connect(&ledger, "generic", None, port, "normal").unwrap();
    let folder = Path::new(config["profile"].as_str().unwrap());
    let agent = Agent::open(folder).unwrap();
    for session in ["first", "second"] {
        let turn = json!({"session":session,"turn":"1","user":"合成","assistant":"答复"});
        assert_eq!(
            agent.submit(&turn).unwrap_err().0,
            "turn_queued:service_unavailable"
        );
    }
    // Simulate a damaged file, independently of the sender and receiver.
    let queue = rusqlite::Connection::open(folder.join("outbox.sqlite3")).unwrap();
    queue
        .execute(
            "UPDATE turns SET body=zeroblob(length(body)) WHERE rowid=1",
            [],
        )
        .unwrap();
    drop(queue);
    drop(offline);
    let _server = host(&ledger, port);
    assert_eq!(agent.flush().unwrap_err().0, "invalid_outbox");
    assert_eq!(agent.status().unwrap()["ready"], 1);
    let retry = agent
        .submit(&json!({"session":"second","turn":"1","user":"合成","assistant":"答复"}))
        .unwrap();
    assert_eq!(retry["created"], false);
}
