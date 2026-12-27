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
        for (mode, expected) in [
            ("express", None),
            ("extra", Some("invalid_express_scope")),
            ("duplicate", Some("unexpected_display_event")),
        ] {
            let path = tmp.path().join(format!("合成 Maneki {mode}.mjs"));
            std::fs::write(
                &path,
                include_str!("fixture.mjs").replace("FIXTURE_MODE", mode),
            )?;
            let result = check(&[path.into_os_string()]);
            if let Some(code) = expected {
                assert_eq!(result.unwrap_err().0, code)
            } else {
                result?
            }
        }
        Ok(())
    }
}
