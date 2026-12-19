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
    requests: Option<Sender<Value>>,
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

impl Core {
    pub fn start(binary: &Path, root: &Path, port: u16) -> Result<Self, Failure> {
        if !binary.is_absolute() || !binary.is_file() {
            return Err("missing_core");
        }
        let mut cmd = Command::new(binary);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .arg("desktop")
            .arg(root)
            .arg("--port")
            .arg(port.to_string())
            .current_dir(binary.parent().ok_or("missing_core")?)
            .env("PYINSTALLER_RESET_ENVIRONMENT", "1")
            .env_remove("EVERNOOK_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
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
        let (tx, rx) = mpsc::channel::<Value>();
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
            Some(ready) if ready.port != 0 && (port == 0 || ready.port == port) => Ok(Self {
                child,
                requests: Some(tx),
                replies,
                ready,
            }),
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
    use std::path::PathBuf;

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
    #[ignore = "requires EVERNOOK_TEST_CORE pointing to a frozen binary"]
    fn real_core_exclusivity_write_restart_and_release() {
        let binary = PathBuf::from(std::env::var_os("EVERNOOK_TEST_CORE").unwrap());
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("桌面 临时账本");
        let mut first = Core::start(&binary, &root, 0).unwrap();
        let port = first.ready.port;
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
