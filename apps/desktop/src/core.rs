//! Own a single child and serialize bounded requests over its private pipes.
use serde::Deserialize;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

pub type Failure = &'static str;

pub fn viewer_url(raw: &str) -> Result<tauri::Url, Failure> {
    let url = tauri::Url::parse(raw).map_err(|_| "invalid_viewer")?;
    let port = url
        .port()
        .filter(|port| *port > 0)
        .ok_or("invalid_viewer")?;
    let token = url.fragment().ok_or("invalid_viewer")?;
    if raw != format!("http://127.0.0.1:{port}/#{token}")
        || token.len() != 43
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("invalid_viewer");
    }
    Ok(url)
}

#[derive(Deserialize)]
pub struct Ready {
    pub root: String,
    pub port: u16,
    pub viewer: String,
}

pub struct Core {
    child: Child,
    requests: Option<Sender<String>>,
    replies: Receiver<Value>,
    pub ready: Ready,
}

fn read_frame(reader: &mut impl BufRead) -> Option<Value> {
    let mut bytes = Vec::new();
    reader
        .take(1024 * 1024)
        .read_until(b'\n', &mut bytes)
        .ok()?;
    if bytes.last() != Some(&b'\n') {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn stop(child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while let Ok(None) = child.try_wait() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    let _ = child.wait();
}

fn core_command(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The only control channel is our private pipe. CREATE_NO_WINDOW
        // can still allocate a hidden console host for the CLI executable.
        const DETACHED_PROCESS: u32 = 0x00000008;
        cmd.creation_flags(DETACHED_PROCESS);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

impl Core {
    pub fn start(binary: &Path, root: &Path, port: u16) -> Result<Self, Failure> {
        if !binary.is_absolute() || !binary.is_file() {
            return Err("missing_core");
        }
        let mut child = core_command(binary)
            .arg("desktop")
            .arg(root)
            .arg("--port")
            .arg(port.to_string())
            .current_dir(binary.parent().ok_or("missing_core")?)
            .env_remove("EVERNOOK_TOKEN")
            .spawn()
            .map_err(|_| "start_failed")?;
        let mut input = child.stdin.take().expect("piped stdin");
        let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let errors = child.stderr.take().expect("piped stderr");
        let (errors_tx, errors_rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                // Never forward logs, command lines or a traceback to the UI.
                let code = match line.split_whitespace().next() {
                    Some("port_in_use_or_reserved") => "port_busy",
                    Some(
                        "unsafe_runtime_permissions"
                        | "runtime_permissions_unavailable"
                        | "unsafe_runtime_path",
                    ) => "permissions",
                    Some("unsupported_layout") => "layout",
                    Some(
                        "local_fixed_ntfs_required"
                        | "local_volume_required"
                        | "runtime_inside_checkout",
                    ) => "volume",
                    _ => continue,
                };
                let _ = errors_tx.send(code);
            }
        });
        let (tx, rx) = mpsc::channel::<String>();
        let (output_tx, replies) = mpsc::channel();
        thread::spawn(move || {
            while let Some(reply) = read_frame(&mut output) {
                if output_tx.send(reply).is_err() {
                    break;
                }
                let Ok(data) = rx.recv() else { break };
                if writeln!(input, "{data}")
                    .and_then(|_| input.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        let ready = replies
            .recv_timeout(Duration::from_secs(25))
            .ok()
            .and_then(|data| serde_json::from_value::<Ready>(data).ok());
        match ready {
            Some(ready)
                if ready.port != 0
                    && (port == 0 || ready.port == port)
                    && viewer_url(&ready.viewer).is_ok()
                    && Path::new(&ready.root).is_absolute()
                    && Path::new(&ready.root).canonicalize().is_ok_and(|actual| {
                        root.canonicalize().is_ok_and(|expected| expected == actual)
                    }) =>
            {
                Ok(Self {
                    child,
                    requests: Some(tx),
                    replies,
                    ready,
                })
            }
            _ => {
                drop(tx);
                stop(&mut child);
                Err(errors_rx
                    .recv_timeout(Duration::from_millis(200))
                    .unwrap_or("start_failed"))
            }
        }
    }

    pub fn call(&mut self, request: Value) -> Result<Value, Failure> {
        if self.child.try_wait().ok() != Some(None) {
            return Err("core_stopped");
        }
        let request = request.to_string();
        // The native owner pipe's 32 KiB limit includes the newline.
        if request.len() >= 32 * 1024 {
            return Err("request_too_large");
        }
        self.requests
            .as_ref()
            .ok_or("core_stopped")?
            .send(request)
            .map_err(|_| "core_stopped")?;
        self.replies
            .recv_timeout(Duration::from_secs(25))
            .map_err(|_| {
                // A late reply must never become the receipt for the next request.
                self.requests.take();
                "response_lost"
            })
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.requests.take();
        stop(&mut self.child);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    #[cfg(windows)]
    #[test]
    fn background_core_does_not_allocate_a_console() {
        use std::os::windows::process::CommandExt;
        const PROBE: &str = "EVERNOOK_CONSOLE_PROBE";
        if std::env::var_os(PROBE).is_some() {
            // A redirected stdout alone cannot distinguish a hidden console.
            let attached = std::fs::OpenOptions::new()
                .write(true)
                .open("CONOUT$")
                .is_ok();
            println!("console-attached={attached}");
            return;
        }
        let probe = |mut command: Command| {
            let result = command
                .args([
                    "--exact",
                    "core::tests::background_core_does_not_allocate_a_console",
                    "--nocapture",
                ])
                .env(PROBE, "1")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap()
        };
        let exe = std::env::current_exe().unwrap();
        // Exercise the console-subsystem test binary as the child. First
        // confirm that the probe observes the old hidden console.
        let mut hidden = core_command(&exe);
        hidden.creation_flags(0x08000000); // CREATE_NO_WINDOW
        assert!(probe(hidden).contains("console-attached=true"));
        assert!(probe(core_command(&exe)).contains("console-attached=false"));
    }

    fn profile_dir(exe: &Path) -> Option<&Path> {
        let dir = exe.parent()?;
        // Cargo can use either <profile>/deps or
        // <profile>/build/<package>/<hash>/out for test executables.
        if dir.ends_with("deps") {
            dir.parent()
        } else if dir.ends_with("out") {
            dir.ancestors()
                .nth(3)
                .filter(|parent| parent.ends_with("build"))?
                .parent()
        } else {
            None
        }
    }

    #[test]
    fn locate_core_in_both_cargo_test_layouts() {
        for exe in [
            "target/debug/deps/desktop-test",
            "target/debug/build/evernook-desktop/01234567/out/desktop-test",
        ] {
            assert_eq!(profile_dir(Path::new(exe)), Some(Path::new("target/debug")));
        }
        assert_eq!(profile_dir(Path::new("other/test")), None);
        assert_eq!(profile_dir(Path::new("other/out/test")), None);
    }

    fn test_core() -> PathBuf {
        let core = std::env::var_os("EVERNOOK_TEST_CORE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let exe = std::env::current_exe().unwrap();
                profile_dir(&exe)
                    .expect("unknown Cargo layout, set EVERNOOK_TEST_CORE")
                    .join(format!("evernook{}", std::env::consts::EXE_SUFFIX))
            });
        assert!(
            core.is_file(),
            "run cargo build -p evernook --bins before desktop tests (missing {core:?})"
        );
        core
    }

    fn wait_capture(core: &mut Core, ready: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let info = core.call(json!({"op":"capture_status"})).unwrap();
            if ready(&info) {
                return info;
            }
            assert!(Instant::now() < deadline, "unexpected status: {info}");
            thread::sleep(Duration::from_millis(40));
        }
    }

    #[test]
    fn native_pipe_requires_explicit_capture_and_stops_on_exit() {
        let binary = test_core();
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("synthetic");
        let log = home.path().join("模拟会话.jsonl");
        std::fs::write(&log, concat!(
            "{\"type\":\"session\",\"version\":4,\"id\":\"desk-test\",\"delegationDepth\":0,\"isSeeded\":false}\n",
            "{\"seq\":0,\"type\":\"turn/start\",\"data\":{\"turn\":1}}\n",
            "{\"seq\":1,\"type\":\"user/message\",\"surfaceOp\":\"append\",\"time\":1700000000000,\"data\":{\"role\":\"user\",\"source\":{\"kind\":\"user\"},\"content\":[{\"type\":\"text\",\"text\":\"合成样本\"}]}}\n",
            "{\"seq\":2,\"type\":\"assistant/message\",\"surfaceOp\":\"append\",\"time\":1700000000100,\"data\":{\"turn\":1,\"message\":{\"role\":\"assistant\",\"source\":{\"kind\":\"model\"},\"content\":[{\"type\":\"text\",\"text\":\"确认样本\"}]}}}\n",
            "{\"seq\":3,\"type\":\"turn/end\",\"data\":{\"turn\":1,\"reason\":{\"kind\":\"completed\"}}}\n"
        )).unwrap();
        let mut core = Core::start(&binary, &root, 0).unwrap();
        let port = core.ready.port;
        let idle =
            json!({"running":false,"error":null,"completed_text_turns":0,"captured_messages":0});
        let status = json!({"op":"capture_status"});
        let start = json!({"op":"capture_start","path":log});
        let pair = json!({"op":"connect","host":"dsh","capture":"normal"});
        assert_eq!(
            core.call(json!({"op":"model_status"})).unwrap()["config"]["mode"],
            "off"
        );
        assert_eq!(core.call(status.clone()).unwrap(), idle);
        let read_only = json!({"op":"connect","host":"dsh","capture":"off"});
        assert!(core.call(read_only).unwrap()["files"].is_array());
        assert_eq!(
            core.call(start.clone()).unwrap()["error"],
            "capture_not_enabled"
        );
        assert!(core.call(pair.clone()).unwrap()["files"].is_array());
        let profile = &core.call(json!({"op":"profiles"})).unwrap()["profiles"][0];
        assert_eq!(profile["host"], "dsh");
        assert_eq!(profile["entry"], "dsh");
        assert_eq!(profile["capture"], "normal");
        assert_eq!(profile["writer"], "ok");
        assert_eq!(profile["recall"], "ok");
        let sibling =
            binary.with_file_name(format!("evernook-mcp{}", std::env::consts::EXE_SUFFIX));
        if sibling.is_file() {
            let snippet: Value =
                serde_json::from_slice(&std::fs::read(root.join("agent-dsh/dsh.json")).unwrap())
                    .unwrap();
            let command = snippet[0]["insert"][0]["config"]["command"]
                .as_str()
                .unwrap();
            assert_eq!(
                Path::new(command).canonicalize().unwrap(),
                sibling.canonicalize().unwrap()
            );
        }
        assert_eq!(core.call(status.clone()).unwrap(), idle);
        assert_eq!(core.call(start.clone()).unwrap()["running"], true);
        let live = wait_capture(&mut core, |v| v["completed_text_turns"] == 1);
        assert_eq!(live["captured_messages"], 2);
        assert_eq!(live["error"], Value::Null);
        let review = json!({"op":"review","state":"evidence","search":"合成样本","cursor":null});
        let page = core.call(review).unwrap();
        assert_eq!(page["total"], 1);
        let original = core
            .call(json!({"op":"inspect","id":page["items"][0]["id"]}))
            .unwrap();
        assert_eq!(original["text"], "合成样本");
        assert_eq!(original["state"], "evidence");
        assert_eq!(core.call(pair).unwrap()["error"], "capture_running");
        assert_eq!(
            core.call(start.clone()).unwrap()["error"],
            "capture_running"
        );
        let stopped = core.call(json!({"op":"capture_stop"})).unwrap();
        assert_eq!(stopped["running"], false);
        assert_eq!(stopped["captured_messages"], 2);

        let bad = home.path().join("unsupported.jsonl");
        std::fs::write(&bad, b"{}\n").unwrap();
        core.call(json!({"op":"capture_start","path":bad})).unwrap();
        let failure = wait_capture(&mut core, |v| v["running"] == false);
        assert_eq!(failure["error"], "unsupported_dsh_session");
        assert_eq!(core.call(start).unwrap()["running"], true);
        let replay = wait_capture(&mut core, |v| v["completed_text_turns"] == 1);
        assert_eq!(replay["captured_messages"], 0);
        drop(core);
        let mut reopened = Core::start(&binary, &root, port).unwrap();
        assert_eq!(reopened.call(status).unwrap(), idle);
    }

    #[test]
    fn missing_bundle_does_not_create_an_empty_ledger() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("memory");
        let missing = PathBuf::from("missing-app").join("EverNookCore");
        assert_eq!(
            Core::start(&missing, &root, 18765).err(),
            Some("missing_core")
        );
        assert!(!root.exists());
    }

    #[test]
    fn viewer_accepts_only_the_ephemeral_loopback_page() {
        let fragment = "a".repeat(43);
        let good = format!("http://127.0.0.1:48761/#{fragment}");
        assert_eq!(viewer_url(&good).unwrap().as_str(), good);
        for bad in [
            format!("http://127.0.0.1:48761/elsewhere#{fragment}"),
            format!("https://example.invalid/#{fragment}"),
            format!("http://127.0.0.1:48761/?auth=1#{fragment}"),
            format!("http://u@127.0.0.1:48761/#{fragment}"),
            "http://127.0.0.1:48761/".into(),
        ] {
            assert!(viewer_url(&bad).is_err());
        }
    }

    #[test]
    fn real_core_exclusivity_write_restart_and_release() {
        let binary = test_core();
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("桌面 临时账本");
        let mut first = Core::start(&binary, &root, 0).unwrap();
        let port = first.ready.port;
        let too_large =
            json!({"op":"note","id":"big","privacy":"normal","text":"示".repeat(11000)});
        assert_eq!(first.call(too_large), Err("request_too_large"));
        assert_eq!(
            first.call(json!({"op":"ping"})).unwrap(),
            json!({"ok":true})
        );
        assert_eq!(Core::start(&binary, &root, port).err(), Some("port_busy"));
        assert!(viewer_url(&first.ready.viewer).is_ok());
        let note = serde_json::json!({"op":"note","id":"once","privacy":"normal","text":"纸样 🧭"});
        assert_eq!(first.call(note.clone()).unwrap()["created"], true);
        drop(first);
        let mut next = Core::start(&binary, &root, port).unwrap();
        assert_eq!(next.call(note).unwrap()["created"], false);
        drop(next);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    }
}
