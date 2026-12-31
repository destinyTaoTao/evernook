//! Optional interoperability check against an explicitly supplied, trusted
//! Runtime module. No existing display credentials, profiles or chat inputs.
use evernook_host::{Client, run_turn, serve};
use evernook_models::Models;
use evernook_storage::{Ledger, Result, provision_private_directory};
use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

fn node_path(exe: Option<&OsString>) -> Result<PathBuf> {
    if let Some(path) = exe {
        let file = PathBuf::from(path);
        if file.is_absolute() && file.is_file() {
            return Ok(file);
        }
        return Err("absolute_node_path_required".into());
    }
    let name = format!("node{}", env::consts::EXE_SUFFIX);
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .map(|p| p.join(&name))
        .find(|p| p.is_file())
        .ok_or_else(|| "node_required".into())
}

struct Runtime {
    child: Child,
    signals: Receiver<&'static str>,
}

impl Runtime {
    fn start(node: &Path, entry: &Path, home: &Path) -> Result<Self> {
        let mut cmd = Command::new(node);
        cmd.env_clear()
            .current_dir(home)
            .args([
                "--input-type=module",
                "--eval",
                include_str!("bootstrap.mjs"),
                "--",
            ])
            .arg(entry)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for name in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TMPDIR",
            "TEMP",
            "TMP",
            "CFFIXED_USER_HOME",
        ] {
            cmd.env(name, home);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let root = env::var_os("SystemRoot").ok_or("missing_system_root")?;
            cmd.creation_flags(0x08000000)
                .env("SystemRoot", &root)
                .env("WINDIR", &root);
        }
        let (sender, signals) = mpsc::sync_channel(4);
        let mut runtime = Self {
            child: cmd.spawn().map_err(|_| "node_start_failed")?,
            signals,
        };
        let stdout = runtime.child.stdout.take().ok_or("missing_stdout")?;
        thread::Builder::new().spawn(move || {
            for line in BufReader::new(stdout.take(1024 * 1024))
                .lines()
                .map_while(std::result::Result::ok)
            {
                let signal = match line.as_str() {
                    "evernook-check:ready" => "ready",
                    "evernook-check:scope" => "invalid_express_scope",
                    "evernook-check:event" => "unexpected_display_event",
                    "evernook-check:stopped" => "stopped",
                    _ => continue,
                };
                if sender.send(signal).is_err() {
                    break;
                }
            }
        })?;
        runtime.expect("ready")?;
        Ok(runtime)
    }

    fn expect(&self, expected: &str) -> Result<()> {
        match self.signals.recv_timeout(Duration::from_secs(15)) {
            Ok(event) if event == expected => Ok(()),
            Ok("invalid_express_scope") => Err("invalid_express_scope".into()),
            Ok("unexpected_display_event") => Err("unexpected_display_event".into()),
            Err(mpsc::RecvTimeoutError::Timeout) => Err("runtime_timeout".into()),
            _ => Err("runtime_protocol_failed".into()),
        }
    }

    fn finish(mut self) -> Result<()> {
        self.child.stdin.take();
        self.expect("stopped")?;
        if self.wait()? {
            Ok(())
        } else {
            Err("runtime_exit_failed".into())
        }
    }

    fn wait(&mut self) -> Result<bool> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status.success());
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.child.stdin.take();
        if !self.wait().unwrap_or(false) && matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn display(root: &Path, credential: &Path) -> Result<()> {
    let book = Ledger::create(root.join("display-smoke"))?;
    let token = book.pair("synthetic", &["capture", "recall"])?;
    let models = Models::new(&book, None)?;
    let ledger = book.clone();
    let service = serve(&book, 0, move |token, op, args| match op {
        "session.end" => models.end_session(token, args),
        "capture" | "capture.receipt" | "evidence" => ledger.rpc(token, op, args),
        _ => Err("unexpected_operation".into()),
    })?;
    let client = Client::new(service.port(), &token)?;
    let answer = format!("hello\nworld\u{202e} {}", "🌲".repeat(100));
    let turn = |replay: bool| {
        run_turn(
            &client,
            "synthetic",
            "first",
            "fixture",
            |_| {
                if replay {
                    Err("replay_regenerated".into())
                } else {
                    Ok(answer.clone())
                }
            },
            false,
            Some(credential),
        )
    };
    let first = turn(false)?;
    let replay = turn(true)?;
    if first["replayed"] != false
        || replay["replayed"] != true
        || first["text"] != answer
        || replay["text"] != answer
        || first["assistant_id"] != replay["assistant_id"]
        || first["user_id"] != replay["user_id"]
    {
        return Err("invalid_synthetic_replay".into());
    }
    Ok(())
}

pub fn check(args: &[OsString]) -> Result<()> {
    let (entry, node) = match args {
        [entry] => (entry, None),
        [entry, flag, node] if flag == "--node" => (entry, Some(node)),
        _ => return Err("expected_runtime_module".into()),
    };
    let entry = Path::new(entry);
    if !entry.is_absolute() || !entry.is_file() {
        return Err("absolute_runtime_module_required".into());
    }
    let node = node_path(node)?;
    let temp = tempfile::Builder::new().prefix("en-display-").tempdir()?;
    let home = temp.path().join("host");
    provision_private_directory(&home)?;
    let runtime = Runtime::start(&node, entry, &home)?;
    display(temp.path(), &home.join("express.json"))?;
    runtime.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::{
        collections::HashMap,
        io::Write,
        net::{TcpListener, TcpStream},
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    const CLIENT_ID: &str = "client-123456789abc";
    const INSTANCE_ID: &str = "rt-123456789abc";
    const ROOT_TOKEN: &str = "temporary-fixture";
    const TOKEN: &str = "ssssssssssssssssssssssssssssssssssssssss";

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Express,
        Extra,
        Duplicate,
    }

    struct MockState {
        paired: bool,
        say_count: usize,
        events: Vec<Value>,
        delivered_to_subscriber: bool,
        acked_by_subscriber: bool,
        subscriber_waiting: bool,
        done: bool,
        error: Option<String>,
    }

    struct RustManekiMock {
        port: u16,
        mode: Mode,
        stop: Arc<AtomicBool>,
        state: Arc<(Mutex<MockState>, Condvar)>,
        worker: Option<thread::JoinHandle<()>>,
    }

    fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
        let mut block = [0u8; 64];
        if key.len() > 64 {
            block[..32].copy_from_slice(&Sha256::digest(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for i in 0..64 {
            ipad[i] ^= block[i];
            opad[i] ^= block[i];
        }
        let mut inner = Sha256::new();
        inner.update(ipad);
        inner.update(msg);
        let inner_hash = inner.finalize();
        let mut outer = Sha256::new();
        outer.update(opad);
        outer.update(inner_hash);
        outer
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    struct HttpRequest {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    fn read_request(reader: &mut BufReader<&TcpStream>) -> std::io::Result<Option<HttpRequest>> {
        let mut head = Vec::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                return Ok(None);
            }
            head.push(line);
            if head.last().is_some_and(|l| l == "\r\n" || l == "\n") {
                break;
            }
        }
        let mut parts = head[0].split_whitespace();
        let method = parts.next().unwrap_or_default().to_owned();
        let path = parts.next().unwrap_or_default().to_owned();
        let mut headers = HashMap::new();
        for line in &head[1..] {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
        let len: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        if len > 0 {
            reader.read_exact(&mut body)?;
        }
        Ok(Some(HttpRequest {
            method,
            path,
            headers,
            body,
        }))
    }

    fn write_json(stream: &mut TcpStream, status: &str, keep_alive: bool, data: &Value) {
        let body = serde_json::to_vec(data).unwrap();
        let conn = if keep_alive { "keep-alive" } else { "close" };
        let header = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: {conn}\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&body);
        let _ = stream.flush();
    }

    impl RustManekiMock {
        fn start(mode: Mode) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let state = Arc::new((
                Mutex::new(MockState {
                    paired: false,
                    say_count: 0,
                    events: Vec::new(),
                    delivered_to_subscriber: false,
                    acked_by_subscriber: false,
                    subscriber_waiting: false,
                    done: false,
                    error: None,
                }),
                Condvar::new(),
            ));
            let stop_c = Arc::clone(&stop);
            let state_c = Arc::clone(&state);
            let worker = thread::spawn(move || {
                let mut handlers = Vec::new();
                while !stop_c.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                            let state_h = Arc::clone(&state_c);
                            let stop_h = Arc::clone(&stop_c);
                            handlers.push(thread::spawn(move || {
                                Self::handle_connection(stream, port, mode, &state_h, &stop_h);
                            }));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
                for h in handlers {
                    let _ = h.join();
                }
            });
            Self {
                port,
                mode,
                stop,
                state,
                worker: Some(worker),
            }
        }

        fn record_error(state: &(Mutex<MockState>, Condvar), msg: impl Into<String>) {
            let mut guard = state.0.lock().unwrap();
            if guard.error.is_none() {
                guard.error = Some(msg.into());
            }
            state.1.notify_all();
        }

        fn handle_connection(
            mut stream: TcpStream,
            port: u16,
            mode: Mode,
            state: &(Mutex<MockState>, Condvar),
            stop: &AtomicBool,
        ) {
            let mut health_seen = false;
            loop {
                let req = {
                    let peer = match stream.try_clone() {
                        Ok(s) => s,
                        Err(_) => break,
                    };
                    let mut reader = BufReader::new(&peer);
                    match read_request(&mut reader) {
                        Ok(Some(req)) => req,
                        _ => break,
                    }
                };
                match req.path.as_str() {
                    "/_mock/wait" => {
                        let mut guard = state.0.lock().unwrap();
                        guard.subscriber_waiting = true;
                        state.1.notify_all();
                        let deadline = Instant::now() + Duration::from_secs(15);
                        while guard.events.is_empty()
                            && !guard.done
                            && !stop.load(Ordering::Acquire)
                        {
                            let left = deadline.saturating_duration_since(Instant::now());
                            if left.is_zero() {
                                break;
                            }
                            let (g, _) = state
                                .1
                                .wait_timeout(guard, left.min(Duration::from_millis(50)))
                                .unwrap();
                            guard = g;
                        }
                        guard.delivered_to_subscriber = true;
                        let events = Value::Array(guard.events.clone());
                        drop(guard);
                        write_json(&mut stream, "200 OK", false, &events);
                        break;
                    }
                    "/_mock/ack" => {
                        let mut guard = state.0.lock().unwrap();
                        guard.acked_by_subscriber = true;
                        state.1.notify_all();
                        drop(guard);
                        write_json(&mut stream, "200 OK", false, &json!({"ok": true}));
                        break;
                    }
                    "/v1/pair" => {
                        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                        let ok = req.method == "POST"
                            && req.headers.get("authorization").map(String::as_str)
                                == Some(&format!("Bearer {ROOT_TOKEN}"))
                            && body == json!({"name": "evernook-fixture", "scopes": "express"});
                        if !ok {
                            Self::record_error(state, "invalid /v1/pair request");
                            write_json(&mut stream, "400 Bad Request", false, &json!({}));
                            break;
                        }
                        let mut guard = state.0.lock().unwrap();
                        if guard.paired {
                            drop(guard);
                            Self::record_error(state, "duplicate /v1/pair");
                            write_json(&mut stream, "409 Conflict", false, &json!({}));
                            break;
                        }
                        guard.paired = true;
                        if mode == Mode::Extra {
                            guard.done = true;
                            state.1.notify_all();
                        }
                        drop(guard);
                        let scopes = if mode == Mode::Extra {
                            json!(["express", "remind"])
                        } else {
                            json!(["express"])
                        };
                        write_json(
                            &mut stream,
                            "200 OK",
                            false,
                            &json!({"clientId": CLIENT_ID, "token": TOKEN, "scopes": scopes}),
                        );
                        break;
                    }
                    "/v1/health" => {
                        let paired = state.0.lock().unwrap().paired;
                        let challenge = req
                            .headers
                            .get("x-maneki-challenge")
                            .map(String::as_str)
                            .unwrap_or_default();
                        let ok = paired
                            && mode != Mode::Extra
                            && req.method == "GET"
                            && !req.headers.contains_key("authorization")
                            && req.headers.get("x-maneki-client-id").map(String::as_str)
                                == Some(CLIENT_ID)
                            && challenge.len() == 43;
                        if !ok {
                            Self::record_error(state, "invalid /v1/health request");
                            write_json(&mut stream, "400 Bad Request", false, &json!({}));
                            break;
                        }
                        let key = Sha256::digest(TOKEN.as_bytes());
                        let source = json!([
                            "maneki-client-proof-v2",
                            CLIENT_ID,
                            challenge,
                            INSTANCE_ID,
                            port
                        ])
                        .to_string();
                        let proof = hmac_sha256_hex(&key, source.as_bytes());
                        health_seen = true;
                        write_json(
                            &mut stream,
                            "200 OK",
                            true,
                            &json!({
                                "status": "ok",
                                "protocolVersion": 2,
                                "instanceId": INSTANCE_ID,
                                "clientProof": proof
                            }),
                        );
                    }
                    "/v1/expressions/say" => {
                        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                        let only_text = body.as_object().is_some_and(|m| {
                            m.len() == 1 && m.get("text").is_some_and(Value::is_string)
                        });
                        let ok = health_seen
                            && mode != Mode::Extra
                            && req.method == "POST"
                            && req.headers.get("authorization").map(String::as_str)
                                == Some(&format!("Bearer {TOKEN}"))
                            && only_text;
                        if !ok {
                            Self::record_error(state, "invalid /v1/expressions/say request");
                            write_json(&mut stream, "400 Bad Request", false, &json!({}));
                            break;
                        }
                        let mut guard = state.0.lock().unwrap();
                        if !guard.paired {
                            drop(guard);
                            Self::record_error(state, "say before pair");
                            write_json(&mut stream, "400 Bad Request", false, &json!({}));
                            break;
                        }
                        guard.say_count += 1;
                        let event = json!({"kind": "expression.say", "payload": body});
                        guard.events.push(event.clone());
                        if mode == Mode::Duplicate {
                            guard.events.push(event);
                        }
                        state.1.notify_all();
                        if guard.subscriber_waiting {
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !guard.acked_by_subscriber && !stop.load(Ordering::Acquire) {
                                let left = deadline.saturating_duration_since(Instant::now());
                                if left.is_zero() {
                                    break;
                                }
                                let (g, _) = state
                                    .1
                                    .wait_timeout(guard, left.min(Duration::from_millis(50)))
                                    .unwrap();
                                guard = g;
                            }
                        }
                        drop(guard);
                        write_json(
                            &mut stream,
                            "202 Accepted",
                            false,
                            &json!({"accepted": true}),
                        );
                        break;
                    }
                    other => {
                        Self::record_error(state, format!("unexpected path {other}"));
                        write_json(&mut stream, "404 Not Found", false, &json!({}));
                        break;
                    }
                }
            }
        }

        fn mark_paired(&self) {
            self.state.0.lock().unwrap().paired = true;
        }

        fn finish(mut self) -> Vec<Value> {
            self.stop.store(true, Ordering::Release);
            self.state.1.notify_all();
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
            let guard = self.state.0.lock().unwrap();
            assert_eq!(guard.error, None, "mock server assertion failed");
            assert!(guard.paired, "expected /v1/pair to run");
            let expected_count = usize::from(self.mode != Mode::Extra);
            assert_eq!(guard.say_count, expected_count);
            guard.events.clone()
        }
    }

    impl Drop for RustManekiMock {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.state.1.notify_all();
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    // Minimal Node shim without node:http or node:crypto: verifies bootstrap
    // env isolation and delegates HTTP pairing/health/say to RustManekiMock.
    fn bootstrap_shim(port: u16) -> String {
        format!(
            r#"import {{ strict as assert }} from 'node:assert';
import {{ realpathSync }} from 'node:fs';
import {{ join }} from 'node:path';

export async function startRuntime({{configDir, port, notifier}}) {{
  assert.equal(configDir, join(process.cwd(), 'runtime'));
  assert.equal(port, 0);
  assert.equal((await notifier.notify()).status, 'accepted');
  for (const key of ['DEEPSEEK_API_KEY', 'EVERNOOK_TOKEN', 'EVERNOOK_MANEKI_TOKEN_FILE', 'NODE_OPTIONS']) {{
    assert.equal(process.env[key], undefined);
  }}
  for (const key of ['HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP', 'TMPDIR']) {{
    assert.equal(realpathSync(process.env[key]), realpathSync(process.cwd()));
  }}
  let show;
  const base = 'http://127.0.0.1:{port}';
  const watcher = fetch(base + '/_mock/wait').then(async res => {{
    if (!res.ok) return;
    for (const ev of await res.json()) show?.(ev);
    await fetch(base + '/_mock/ack').catch(() => {{}});
  }}).catch(() => {{}});
  return {{
    rootToken: '{ROOT_TOKEN}',
    instanceId: '{INSTANCE_ID}',
    port: {port},
    feed: {{ subscribe(fn) {{ show = fn; }} }},
    async stop() {{ await watcher; }}
  }};
}}
"#
        )
    }

    #[test]
    fn entry_is_mandatory_and_environment_cannot_select_a_runtime() {
        for args in [
            vec![],
            vec!["runtime.js".into()],
            vec!["--profile".into(), "desktop".into()],
        ] {
            assert!(check(&args).is_err());
        }
    }

    #[test]
    fn rust_http_mock_verifies_handshake_sanitization_and_replay_without_node() -> Result<()> {
        let mock = RustManekiMock::start(Mode::Express);
        mock.mark_paired();
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().join("host");
        provision_private_directory(&home)?;
        let credential = home.join("express.json");
        let mut handle = evernook_storage::create_private_file(&credential)?;
        handle.write_all(
            json!({
                "clientId": CLIENT_ID,
                "instanceId": INSTANCE_ID,
                "baseUrl": format!("http://127.0.0.1:{}", mock.port),
                "scopes": ["express"],
                "token": TOKEN,
            })
            .to_string()
            .as_bytes(),
        )?;
        handle.sync_all()?;
        drop(handle);
        display(tmp.path(), &credential)?;
        let events = mock.finish();
        assert_eq!(events.len(), 1);
        let text = events[0]["payload"]["text"].as_str().unwrap();
        assert_eq!(text, format!("hello world {}…", "🌲".repeat(73)));
        assert!(text.encode_utf16().count() <= 160);
        Ok(())
    }

    #[test]
    fn synthetic_runtime_observes_one_safe_event_and_rejects_broader_scope() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("fixture.mjs");
        std::fs::write(&file, [])?;
        assert_eq!(
            check(&[file.into_os_string(), "--node".into(), "relative".into()])
                .unwrap_err()
                .0,
            "absolute_node_path_required"
        );
        for (tag, mode, expected) in [
            ("express", Mode::Express, None),
            ("extra", Mode::Extra, Some("invalid_express_scope")),
            (
                "duplicate",
                Mode::Duplicate,
                Some("unexpected_display_event"),
            ),
        ] {
            let mock = RustManekiMock::start(mode);
            let path = tmp.path().join(format!("合成 Maneki {tag}.mjs"));
            std::fs::write(&path, bootstrap_shim(mock.port))?;
            let result = check(&[path.into_os_string()]);
            mock.finish();
            if let Some(code) = expected {
                assert_eq!(result.unwrap_err().0, code)
            } else {
                result?
            }
        }
        Ok(())
    }
}
