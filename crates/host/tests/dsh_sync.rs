use evernook_host::{Client, connect, follow_dsh, serve, sync_session};
use evernook_storage::{Ledger, authorize};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    thread,
    time::{Duration, Instant},
};

fn records(session: &str) -> Vec<Value> {
    let mut rows = vec![
        json!({"type":"session","version":4,"isSeeded":false,"delegationDepth":0,"id":session}),
    ];
    let mut event = |kind: &str, data: Value| {
        rows.push(json!({
            "type":kind,"seq":rows.len()-1,"surfaceOp":"append","data":data,"time":1700000000000_i64
        }))
    };
    event("turn/start", json!({"turn":1}));
    for (source, body) in [("context", "injected"), ("user", "fixture question")] {
        event(
            "user/message",
            json!({"role":"user","source":{"kind":source},"content":[{"type":"text","text":body}]}),
        );
    }
    event(
        "assistant/message",
        json!({"turn":1,"message":{"role":"assistant","source":{"kind":"model"},"content":[{"type":"text","text":"interim"}]}}),
    );
    event("tool/result", json!({"text":"tool"}));
    event(
        "assistant/message",
        json!({"turn":1,"message":{"role":"assistant","source":{"kind":"model"},
        "content":[{"type":"reasoning","text":"not visible"},{"type":"text","text":"fixture answer"}]}}),
    );
    event("turn/end", json!({"turn":1,"reason":{"kind":"completed"}}));
    event("turn/start", json!({"turn":2}));
    event(
        "user/message",
        json!({"role":"user","source":{"kind":"user"},"content":[{"type":"text","text":"aborted"}]}),
    );
    event("turn/end", json!({"turn":2,"reason":{"kind":"aborted"}}));
    rows
}

fn encode(rows: &[Value], compressed: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    for item in rows {
        serde_json::to_writer(&mut bytes, item).unwrap();
        bytes.push(b'\n');
    }
    if compressed {
        compress_to_vec(bytes.as_slice(), CompressionLevel::Fastest)
    } else {
        bytes
    }
}

fn start(ledger: &Ledger) -> evernook_host::Server {
    let service = ledger.clone();
    serve(ledger, 0, move |token, op, args| {
        if op == "session.end" {
            service.read(|db| authorize(db, token, "capture"))?;
            Ok(Value::Null)
        } else {
            service.rpc(token, op, args)
        }
    })
    .unwrap()
}

#[test]
fn only_completed_direct_text_is_read_and_replay_keeps_source_and_time_in_both_encodings() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("dsh")).unwrap();
    let server = start(&ledger);
    let writer = Client::new(server.port(), &ledger.pair("sync", &["capture"]).unwrap()).unwrap();
    let reader = Client::new(
        server.port(),
        &ledger.pair("other-host", &["recall"]).unwrap(),
    )
    .unwrap();
    let rows = records("case");
    let mut saved = None;
    for (name, compressed) in [("session.v4.jsonl", false), ("session.v4.jsonl.zstd", true)] {
        let log = tmp.path().join(name);
        let body = [
            encode(&rows[..4], compressed),
            encode(&rows[4..], compressed),
        ]
        .concat();
        fs::write(&log, &body).unwrap();
        assert_eq!(
            sync_session(&writer, &log, false, false, None).unwrap(),
            json!({"completed_text_turns":1})
        );
        let mut ids = Vec::new();
        for seq in 0..10 {
            let receipt = writer
                .call(
                    "capture.receipt",
                    &json!({"session":"case","source":format!("dsh-{seq}")}),
                )
                .unwrap();
            if !matches!(seq, 2 | 5) {
                assert!(receipt.is_null());
                continue;
            }
            let evidence = reader
                .call("evidence", &json!({"evidence":receipt["id"]}))
                .unwrap();
            assert_eq!(evidence["occurred"], "2023-11-14T22:13:20.000000+00:00");
            assert_eq!(
                evidence["text"],
                if seq == 2 {
                    "fixture question"
                } else {
                    "fixture answer"
                }
            );
            ids.push(receipt["id"].clone());
        }
        if let Some(previous) = &saved {
            assert_eq!(&ids, previous);
        }
        saved = Some(ids);
    }
    let ids = saved.unwrap();
    ledger.hide(ids[0].as_str().unwrap(), false).unwrap();
    ledger.hide(ids[1].as_str().unwrap(), true).unwrap();
    sync_session(
        &writer,
        &tmp.path().join("session.v4.jsonl"),
        false,
        false,
        None,
    )
    .unwrap();
    for id in ids {
        assert!(reader.call("evidence", &json!({"evidence":id})).is_err());
    }
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "watcher did not reach expected state"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_selected_log_can_be_followed_stopped_and_replayed_with_activity_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("dsh")).unwrap();
    let server = start(&ledger);
    let port = server.port();
    let log = tmp.path().join("session.v4.jsonl.zstd");
    let rows = records("follow");
    let bytes = encode(&rows, true);
    fs::write(&log, &bytes[..bytes.len() - 1]).unwrap();
    for (host, privacy, error) in [
        ("codex", "normal", "unsupported_hook"),
        ("dsh", "", "capture_not_enabled"),
    ] {
        let config = connect(&ledger, host, None, port, privacy).unwrap();
        let profile = Path::new(config["profile"].as_str().unwrap());
        assert_eq!(follow_dsh(profile, &log, port).err().unwrap().0, error);
    }
    let config = connect(&ledger, "dsh", None, port, "private").unwrap();
    let profile = Path::new(config["profile"].as_str().unwrap());
    assert!(follow_dsh(profile, &log, port ^ 1).is_err());
    let mut watcher = follow_dsh(profile, &log, port).unwrap();
    assert_eq!(
        watcher.status(),
        json!({"running":true,"completed_text_turns":0,"captured_messages":0,"error":null})
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .unwrap()
        .write_all(&bytes[bytes.len() - 1..])
        .unwrap();
    wait_for(|| watcher.status()["completed_text_turns"] == 1);
    watcher.stop();
    assert_eq!(
        watcher.status(),
        json!({"running":false,"completed_text_turns":1,"captured_messages":2,"error":null})
    );
    ledger
        .read(|db| {
            let count: i64 =
                db.query_row("SELECT count(*) FROM evidence WHERE privacy=1", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(count, 2);
            Ok(())
        })
        .unwrap();
    let watcher = follow_dsh(profile, &log, port).unwrap();
    wait_for(|| watcher.status()["completed_text_turns"] == 1);
    assert_eq!(watcher.status()["captured_messages"], 0);
    fs::rename(&log, tmp.path().join("old.zstd")).unwrap();
    fs::write(&log, &bytes).unwrap();
    wait_for(|| watcher.status()["running"] == false);
    assert_eq!(watcher.status()["error"], "dsh_log_replaced");
}

#[test]
fn torn_frames_forks_gaps_and_nested_turns_never_reach_capture() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("ledger")).unwrap();
    let server = start(&ledger);
    let client = Client::new(server.port(), &ledger.pair("log", &["capture"]).unwrap()).unwrap();
    let path = tmp.path().join("session.zstd");
    let rows = records("invalid");
    let rejected = |bytes: &[u8], error: &str| {
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            sync_session(&client, &path, false, false, None)
                .unwrap_err()
                .0,
            error
        );
        assert!(
            client
                .call(
                    "capture.receipt",
                    &json!({"session":"invalid","source":"dsh-2"})
                )
                .unwrap()
                .is_null()
        );
    };
    let mut bytes = encode(&rows, true);
    rejected(&bytes[..bytes.len() - 1], "dsh_log_incomplete");
    *bytes.last_mut().unwrap() ^= 1;
    rejected(&bytes, "invalid_dsh_log");
    for (index, key, field, error) in [
        (0, "origin", Value::Null, "unsupported_dsh_session"),
        (
            0,
            "parentSession",
            json!("parent"),
            "unsupported_dsh_session",
        ),
        (0, "version", json!(5), "unsupported_dsh_session"),
        (1, "seq", json!(1), "invalid_dsh_sequence"),
        (3, "time", json!(-1), "invalid_dsh_time"),
        (5, "type", json!("turn/start"), "invalid_dsh_turn"),
    ] {
        let mut invalid = rows.clone();
        invalid[index][key] = field;
        rejected(&encode(&invalid, true), error);
    }
}

#[test]
fn legacy_timestamp_retry_preserves_the_original_instant() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("ledger")).unwrap();
    let server = serve(&ledger, 0, |_, op, args| {
        if op == "session.end" {
            return Ok(Value::Null);
        }
        if op != "capture" {
            return Err("unknown_operation".into());
        }
        if !args["occurred_at"].is_string() {
            return Err("invalid_timestamp".into());
        }
        if args["occurred_at"] != "2023-11-14T22:13:20.000000+00:00" {
            return Err("wrong_instant".into());
        }
        Ok(json!({"saved":true,"id":"legacy"}))
    })
    .unwrap();
    let client = Client::new(server.port(), &ledger.pair("legacy", &["capture"]).unwrap()).unwrap();
    let path = tmp.path().join("session.jsonl");
    fs::write(&path, encode(&records("legacy"), false)).unwrap();
    assert_eq!(
        sync_session(&client, &path, false, false, None).unwrap()["completed_text_turns"],
        1
    );
}
