use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread::{self, sleep},
    time::{Duration, Instant},
};
use tempfile::TempDir;

struct Session {
    child: Child,
    rx: Receiver<String>,
    ready: Value,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Session {
    #[track_caller]
    fn start(d: &TempDir, port: u16) -> Self {
        let mut s = Self::spawn(
            Command::new(env!("CARGO_BIN_EXE_evernook"))
                .arg("desktop")
                .arg(d.path().join("book"))
                .args(["--port", &port.to_string()]),
        );
        s.ready = s.receive("desktop startup");
        s
    }
    fn spawn(command: &mut Command) -> Self {
        let mut child = command
            .env_remove("EVERNOOK_TOKEN")
            .env_remove("DEEPSEEK_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            rx,
            ready: Value::Null,
        }
    }
    #[track_caller]
    fn receive(&self, operation: &str) -> Value {
        match self.rx.recv_timeout(Duration::from_secs(10)) {
            Ok(line) => serde_json::from_str(&line).unwrap(),
            Err(error) => panic!(
                "child {} waiting for {operation}: {error:?}",
                self.child.id()
            ),
        }
    }
    fn raw(&mut self, bytes: &[u8]) {
        let input = self.child.stdin.as_mut().unwrap();
        input.write_all(bytes).unwrap();
        input.flush().unwrap();
    }
    #[track_caller]
    fn send(&mut self, msg: Value) -> Value {
        self.raw(format!("{msg}\n").as_bytes());
        // Report only the command or MCP tool name. Frames can contain private notes.
        let operation = msg["op"]
            .as_str()
            .or_else(|| msg["params"]["name"].as_str())
            .unwrap_or("command");
        self.receive(operation)
    }
    fn url(&self) -> (&str, &str) {
        self.ready["viewer"]
            .as_str()
            .unwrap()
            .strip_prefix("http://")
            .unwrap()
            .split_once("/#")
            .unwrap()
    }
    fn request(&self, path: &str, extra: &str, json_body: Option<&str>) -> String {
        let (addr, _) = self.url();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let body = json_body.unwrap_or_default();
        let method = if json_body.is_some() { "POST" } else { "GET" };
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut s = String::new();
        stream.read_to_string(&mut s).unwrap();
        s
    }
    fn finish(&mut self) {
        drop(self.child.stdin.take());
        let start = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            assert!(start.elapsed().as_secs() < 5);
            sleep(Duration::from_millis(20));
        }
        assert!(self.child.wait().unwrap().success());
    }
    fn stop(mut self) {
        self.finish();
        assert!(TcpStream::connect(self.url().0).is_err());
        assert!(
            TcpStream::connect(("127.0.0.1", self.ready["port"].as_u64().unwrap() as u16)).is_err()
        );
    }
}

#[track_caller]
fn activity(app: &mut Session, op: &str, entry: &str) -> Value {
    let rows = app.send(json!({"op":op}));
    let row = rows["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["entry"] == entry)
        .unwrap();
    row["activity"].clone()
}

fn check_activity(data: &Value, reads: u64, writes: u64) {
    assert_eq!(data.as_object().map(|o| o.len()), Some(4));
    assert_eq!(data["reads"], reads);
    assert_eq!(data["writes"], writes);
    for (name, count) in [("last_read", reads), ("last_write", writes)] {
        if count == 0 {
            assert_eq!(data.get(name), Some(&Value::Null));
        } else {
            assert!(chrono::DateTime::parse_from_rfc3339(data[name].as_str().unwrap()).is_ok());
        }
    }
}

fn client(dir: &TempDir, port: u16, host: &str, scope: &str) -> evernook_host::Client {
    let path = dir.path().join(format!("book/agent-{host}/{scope}.token"));
    evernook_host::Client::new(port, &std::fs::read_to_string(path).unwrap()).unwrap()
}

fn turn(id: &str) -> Value {
    json!({"session":"synthetic","turn":id,"user":"fixture question","assistant":"fixture answer"})
}

#[test]
fn desktop_activity_counts_one_new_turn_and_rejects_other_scopes_and_replays() {
    let dir = TempDir::new().unwrap();
    let mut app = Session::start(&dir, 0);
    let port = app.ready["port"].as_u64().unwrap() as u16;
    for host in ["codex", "generic"] {
        assert_eq!(
            app.send(json!({"op":"connect","host":host,"capture":"normal"}))["host"],
            host
        );
    }
    let reader = client(&dir, port, "generic", "recall");
    let writer = client(&dir, port, "generic", "capture");
    assert!(reader.call("profiles", &json!({})).is_err());
    assert!(writer.call("flush", &json!({})).is_err());
    assert!(reader.call("capture.turn", &turn("first")).is_err());
    assert!(
        writer
            .call("context", &json!({"query":"synthetic-query"}))
            .is_err()
    );
    let event = json!({"session":"synthetic","role":"user","source":"individual",
        "text":"single message","receipt_details":true});
    assert_eq!(writer.call("capture", &event).unwrap()["created"], true);
    check_activity(&activity(&mut app, "profiles", "generic"), 0, 0);
    assert_eq!(
        writer.call("capture.turn", &turn("first")).unwrap()["created"],
        true
    );
    let first = activity(&mut app, "flush", "generic");
    check_activity(&first, 0, 1);
    assert_eq!(
        writer.call("capture.turn", &turn("first")).unwrap()["created"],
        false
    );
    let mut conflict = turn("first");
    conflict["assistant"] = json!("changed reply");
    assert_eq!(
        writer.call("capture.turn", &conflict).unwrap_err().0,
        "source_conflict"
    );
    assert_eq!(activity(&mut app, "profiles", "generic"), first);
    check_activity(&activity(&mut app, "profiles", "codex"), 0, 0);
    app.stop();
}

#[test]
fn desktop_activity_counts_successful_mcp_reads_per_entry_and_ignores_probes() {
    let dir = TempDir::new().unwrap();
    let mut app = Session::start(&dir, 0);
    for host in ["codex", "generic"] {
        assert_eq!(
            app.send(json!({"op":"connect","host":host,"capture":"off"}))["host"],
            host
        );
    }
    check_activity(&activity(&mut app, "profiles", "codex"), 0, 0);
    let mut mcp = Session::spawn(
        Command::new(env!("CARGO_BIN_EXE_evernook-mcp"))
            .args([
                "mcp",
                "--port",
                &app.ready["port"].to_string(),
                "--token-file",
            ])
            .arg(dir.path().join("book/agent-codex/recall.token")),
    );
    for (id, (name, arguments, reads, failed)) in [
        ("memory_map", json!({}), 0, false),
        ("read_topic", json!({"topic":"未知主题"}), 0, true),
        ("recall", json!({"query":"synthetic-query"}), 1, false),
        ("read_topic", json!({"topic":"软件开发"}), 2, false),
        ("read_fact", json!({"slot":"unassigned"}), 3, false),
        ("read_items", json!({"ids":["missing-id"]}), 4, false),
        ("entity", json!({"name":"PRJ-402"}), 5, false),
        (
            "entity",
            json!({"name":"PRJ-402","timeline":true}),
            6,
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let call = mcp.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}}));
        assert!(call["result"]["content"].is_array());
        assert_eq!(call["result"]["isError"] == true, failed);
        check_activity(&activity(&mut app, "profiles", "codex"), reads, 0);
    }
    mcp.finish();
    check_activity(&activity(&mut app, "flush", "generic"), 0, 0);
    check_activity(&activity(&mut app, "flush", "codex"), 6, 0);
    app.stop();
}

#[test]
fn desktop_activity_follows_independent_pair_rotations_and_ends_with_the_service() {
    use evernook_storage::{Ledger, write_private};
    let dir = TempDir::new().unwrap();
    let mut app = Session::start(&dir, 0);
    let port = app.ready["port"].as_u64().unwrap() as u16;
    assert_eq!(
        app.send(json!({"op":"connect","host":"generic","capture":"private"}))["capture"],
        "private"
    );
    let book = Ledger::open(dir.path().join("book")).unwrap();
    let folder = book.root.join("agent-generic");
    let read =
        |client: &evernook_host::Client| client.call("read_fact", &json!({"slot":"fixture"}));
    let reader = client(&dir, port, "generic", "recall");
    let writer = client(&dir, port, "generic", "capture");
    read(&reader).unwrap();
    read(&reader).unwrap();
    let mut payload = turn("first");
    payload["privacy"] = json!(1);
    writer.call("capture.turn", &payload).unwrap();
    let initial = activity(&mut app, "profiles", "generic");
    check_activity(&initial, 2, 1);

    // Rotate in the ledger before distributing the replacement. Stale files
    // must not make a previous credential's activity look current.
    let token = book.pair("generic.recall", &["recall"]).unwrap();
    assert!(read(&reader).is_err());
    let rotated = activity(&mut app, "profiles", "generic");
    check_activity(&rotated, 0, 1);
    assert_eq!(rotated["last_write"], initial["last_write"]);
    write_private(&folder.join("recall.token"), token.as_bytes()).unwrap();
    let new_reader = client(&dir, port, "generic", "recall");
    read(&new_reader).unwrap();
    let active = activity(&mut app, "profiles", "generic");
    check_activity(&active, 1, 1);

    let token = book.pair("generic", &["capture"]).unwrap();
    assert!(writer.call("capture.turn", &turn("second")).is_err());
    let rotated = activity(&mut app, "profiles", "generic");
    check_activity(&rotated, 1, 0);
    assert_eq!(rotated["last_read"], active["last_read"]);
    write_private(&folder.join("capture.token"), token.as_bytes()).unwrap();
    let new_writer = client(&dir, port, "generic", "capture");
    assert_eq!(
        new_writer.call("capture.turn", &payload).unwrap()["created"],
        false
    );
    check_activity(&activity(&mut app, "flush", "generic"), 1, 0);
    payload["turn"] = json!("second");
    new_writer.call("capture.turn", &payload).unwrap();
    check_activity(&activity(&mut app, "profiles", "generic"), 1, 1);
    app.stop();

    let mut next = Session::start(&dir, port);
    check_activity(&activity(&mut next, "profiles", "generic"), 0, 0);
    assert_eq!(
        new_writer.call("capture.turn", &payload).unwrap()["created"],
        false
    );
    read(&new_reader).unwrap();
    check_activity(&activity(&mut next, "profiles", "generic"), 1, 0);
    next.stop();
}

#[test]
fn private_pipe_rejects_malformed_and_oversized_frames_and_releases_both_ports() {
    let dir = TempDir::new().unwrap();
    let mut app = Session::start(&dir, 0);
    assert_eq!(app.send(json!({"op":"ping"})), json!({"ok":true}));
    let mut large = vec![b' '; 32768];
    large.extend_from_slice(b"{\"op\":\"note\",\"id\":\"should-not-exist\",\"text\":\"ignored\",\"privacy\":\"normal\"}\n{\"op\":\"ping\"}\n");
    app.raw(&large);
    assert_eq!(app.receive("oversized frame")["error"], "invalid_request");
    assert_eq!(app.receive("ping")["ok"], true);
    for msg in [
        json!({"op":"note","id":"x","text":"missing privacy"}),
        json!({"op":"note","id":"x","text":"unsafe","privacy":0}),
        json!({"op":"note","id":"x","text":"unsafe","privacy":"normal","other":true}),
        json!({"op":"owner_decide","id":"x","accept":true}),
        json!({"op":"purge","id":"x"}),
        json!({"op":"ping","extra":true}),
    ] {
        assert!(app.send(msg)["error"].is_string());
    }
    // Remote ad-hoc `model_probe` must require explicit `consent: true`.
    assert_eq!(
        app.send(json!({
            "op": "model_probe",
            "base_url": "https://api.example.invalid/v1",
            "remote": true,
            "key_env": "EVERNOOK_TEST_KEY"
        }))["error"],
        "remote_consent_required"
    );
    assert_eq!(app.send(json!({"op":"profiles"}))["profiles"], json!([]));
    let note = json!({"op":"note","id":"one","text":"普通手记","privacy":"normal"});
    assert_eq!(app.send(note.clone())["created"], true);
    let port = app.ready["port"].as_u64().unwrap() as u16;
    app.stop();
    let mut next = Session::start(&dir, port);
    assert_eq!(next.send(note)["created"], false);
    next.stop();
}

#[test]
fn viewer_denies_cross_origin_and_private_data_revalidates_cache_and_checks_lengths() {
    let dir = TempDir::new().unwrap();
    let mut app = Session::start(&dir, 0);
    let (addr, token) = app.url();
    assert_eq!(token.len(), 43);
    assert!(addr.starts_with("127.0.0.1:"));
    assert!(addr.split(':').nth(1).unwrap().parse::<u16>().unwrap() >= 49152);
    let auth = format!("Authorization: Bearer {token}\r\n");
    for path in ["/", "/watch.js", "/graph.js", "/explorer.js", "/watch.css"] {
        let page = app.request(path, "", None);
        assert!(page.contains("200 OK"));
        assert!(page.contains("frame-ancestors 'none'"));
        assert!(!page.contains(token));
    }
    for extra in [
        "".to_owned(),
        format!("{auth}Origin: https://example.invalid\r\n"),
        format!("{auth}{auth}"),
    ] {
        assert!(
            app.request("/snapshot", &extra, None)
                .contains("403 Forbidden")
        );
        assert!(
            app.request("/query", &extra, Some(r#"{"resource":"evidence"}"#))
                .contains("403 Forbidden")
        );
    }
    assert!(
        app.request(
            "/query",
            &format!("{auth}Content-Length: 2\r\n"),
            Some("{}")
        )
        .contains("400 Bad Request")
    );
    assert!(
        app.request("/query", &auth, Some(r#"{"resource":"runs"}"#))
            .contains("403 Forbidden")
    );
    assert!(
        app.request(
            "/query",
            &auth,
            Some(r#"{"resource":"evidence","ceiling":1}"#)
        )
        .contains("400 Bad Request")
    );
    let overview = app.request("/overview", &auth, None);
    let etag = overview
        .lines()
        .find_map(|s| s.strip_prefix("ETag: "))
        .unwrap();
    let conditional = format!("{auth}If-None-Match: {etag}\r\n");
    assert!(
        app.request("/overview", &conditional, None)
            .contains("304 Not Modified")
    );
    let normal = "普通-42";
    let secret = "不可见-99";
    for (id, text, privacy) in [("normal", normal, "normal"), ("private", secret, "private")] {
        assert!(
            app.send(json!({"op":"note","id":id,"text":text,"privacy":privacy}))["id"].is_string()
        );
    }
    let overview = app.request("/overview", &conditional, None);
    assert!(overview.contains("200 OK"));
    assert!(!overview.contains(secret));
    let snapshot = app.request("/snapshot", &auth, None);
    assert!(snapshot.contains(normal) && !snapshot.contains(secret));
    let query = app.request("/query", &auth, Some(r#"{"resource":"evidence"}"#));
    assert!(query.contains(normal) && !query.contains(secret));
    app.stop();
}

#[test]
fn native_picker_command_follows_only_the_chosen_log_and_restarting_never_duplicates_turns() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("session.v4.jsonl");
    let mut log = std::fs::File::create(&path).unwrap();
    writeln!(
        log,
        "{}",
        json!({"type":"session","version":4,"isSeeded":false,
        "delegationDepth":0,"id":"synthetic-session"})
    )
    .unwrap();
    let mut event = |seq: u64, kind: &str, data: Value| {
        writeln!(
            log,
            "{}",
            json!({"type":kind,"seq":seq,"surfaceOp":"append","data":data,
            "time":1700000000000_i64})
        )
        .unwrap();
    };
    event(0, "turn/start", json!({"turn":1}));
    event(
        1,
        "user/message",
        json!({"role":"user","source":{"kind":"user"},
        "content":[{"type":"text","text":"synthetic question"}]}),
    );
    event(2, "tool/result", json!({"text":"internal tool"}));
    event(
        3,
        "assistant/message",
        json!({"turn":1,"message":{"role":"assistant",
        "source":{"kind":"model"},"content":[{"type":"reasoning","text":"internal reasoning"},
        {"type":"text","text":"synthetic reply"}]}}),
    );
    event(
        4,
        "turn/end",
        json!({"turn":1,"reason":{"kind":"completed"}}),
    );
    drop(log);

    let mut app = Session::start(&dir, 0);
    let port = app.ready["port"].as_u64().unwrap() as u16;
    assert_eq!(app.send(json!({"op":"capture_status"}))["running"], false);
    let start = json!({"op":"capture_start","path":path});
    assert!(app.send(start.clone())["error"].is_string());
    assert_eq!(
        app.send(json!({"op":"capture_start","path":"relative.jsonl"}))["error"],
        "absolute_runtime_path_required"
    );
    let connect = json!({"op":"connect","host":"dsh","capture":"normal"});
    assert_eq!(app.send(connect.clone())["capture"], "normal");
    for expected in [2, 0] {
        assert_eq!(app.send(start.clone())["running"], true);
        assert_eq!(app.send(start.clone())["error"], "capture_running");
        assert_eq!(app.send(connect.clone())["error"], "capture_running");
        let wait = Instant::now();
        loop {
            let status = app.send(json!({"op":"capture_status"}));
            assert_eq!(status["error"], Value::Null);
            if status["completed_text_turns"] == 1 {
                assert_eq!(status["captured_messages"], expected);
                break;
            }
            assert!(wait.elapsed() < Duration::from_secs(10));
            sleep(Duration::from_millis(30));
        }
        assert_eq!(app.send(json!({"op":"capture_stop"}))["running"], false);
    }
    app.stop();
    let mut next = Session::start(&dir, port);
    assert_eq!(next.send(json!({"op":"capture_status"}))["running"], false);
    let auth = format!("Authorization: Bearer {}\r\n", next.url().1);
    let page = next.request("/query", &auth, Some(r#"{"resource":"evidence"}"#));
    assert!(page.contains("synthetic question") && page.contains("synthetic reply"));
    assert!(!page.contains("internal"));
    let payload: Value = serde_json::from_str(page.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(payload["total"], 2);
    next.stop();
}

#[test]
fn local_menu_can_keep_notes_offline_without_opening_a_browser_or_accepting_piped_approval() {
    let dir = TempDir::new().unwrap();
    let book = dir.path().join("offline");
    let mut child = Command::new(env!("CARGO_BIN_EXE_evernook"))
        .arg("local")
        .arg(&book)
        .args(["--no-open", "--port", "0"])
        .env_remove("DEEPSEEK_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"1\npublic-sample\np\nclosed-sample\n5\n0\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.matches("已保存").count(), 2);
    assert!(!stdout.contains("closed-sample"));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("trusted_terminal_required")
    );
    let ledger = evernook_storage::Ledger::open(book).unwrap();
    let index = std::fs::read_to_string(ledger.root.join("views").join("MEMORY.md")).unwrap();
    assert!(index.contains("public-sample"));
    assert!(!index.contains("closed-sample"));
    let records = evernook_memory::dashboard(&ledger, "snapshot", &json!({}), false).unwrap();
    assert!(records.to_string().contains("public-sample"));
    assert!(!records.to_string().contains("closed-sample"));
}

#[test]
fn closing_the_desktop_pipe_cancels_the_unsent_partition_before_waiting_for_io() {
    use evernook_models::Models;
    use evernook_storage::Ledger;
    use std::net::TcpListener;
    let dir = TempDir::new().unwrap();
    let ledger = Ledger::create(dir.path().join("book")).unwrap();
    let token = ledger.pair("synthetic", &["capture"]).unwrap();
    for (source, privacy) in [("a", 0), ("b", 1)] {
        ledger
            .capture(
                &token,
                &json!({"session":"one","source":source,"role":"user",
            "text":"fixture","privacy":privacy}),
            )
            .unwrap();
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let provider = listener.local_addr().unwrap();
    let models = Models::desktop(&ledger).unwrap();
    models
        .command(
            "configure",
            &json!({"mode":"local","base_url":format!("http://{provider}/v1"),
        "model":"fixture","micro":true,"dream":false,"at":"21:00","consent":false,"key_env":""}),
        )
        .unwrap();
    models
        .end_session(&token, &json!({"session":"one"}))
        .unwrap();
    drop(models);
    listener.set_nonblocking(true).unwrap();
    let mut app = Session::start(&dir, 0);
    let rpc = ("127.0.0.1", app.ready["port"].as_u64().unwrap() as u16);
    let start = Instant::now();
    let mut request = loop {
        if let Ok((stream, _)) = listener.accept() {
            break stream;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "first request not sent"
        );
        sleep(Duration::from_millis(20));
    };
    request.set_nonblocking(false).unwrap();
    request
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut reader = BufReader::new(&request);
    let mut bytes = None;
    for line in reader.by_ref().lines() {
        let line = line.unwrap();
        if line.is_empty() {
            break;
        }
        if let Some(size) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            bytes = Some(size.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; bytes.unwrap()];
    reader.read_exact(&mut body).unwrap();
    drop(app.child.stdin.take());
    let start = Instant::now();
    while TcpStream::connect(rpc).is_ok() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "service did not stop accepting connections"
        );
        sleep(Duration::from_millis(20));
    }
    let result = json!({"choices":[{"message":{"content":"{\"drafts\":[]}"}}]}).to_string();
    let _ = write!(
        request,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        result.len(),
        result
    );
    drop(request);
    while app.child.try_wait().unwrap().is_none() {
        assert!(
            listener.accept().is_err(),
            "dispatched a second request after desktop exit"
        );
        assert!(start.elapsed() < Duration::from_secs(10));
        sleep(Duration::from_millis(20));
    }
    assert!(listener.accept().is_err());
    assert!(app.child.wait().unwrap().success());
    assert_eq!(
        Models::desktop(&ledger)
            .unwrap()
            .command("model_status", &json!({}))
            .unwrap()["config"]["mode"],
        "local"
    );
}
