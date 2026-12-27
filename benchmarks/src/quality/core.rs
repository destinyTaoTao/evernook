//! Real desktop child, just as in the app. A closed stdin releases it even
//! when the benchmark exits unexpectedly.
use evernook_storage::Result;
use serde_json::Value;
use std::{
    env,
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
const FAILED: &str = "candidate_service_failed";
pub(super) struct Core {
    process: Child,
    pub port: u16,
    pub history: Option<(String, String)>,
}
impl Core {
    pub fn start(exe: &Path, root: &Path, control_case: Option<&str>) -> Result<Self> {
        let book = root.join("memory");
        let mut command = Command::new(exe);
        command.env_clear().current_dir(root);
        for key in ["PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT"] {
            if let Some(val) = env::var_os(key) {
                command.env(key, val);
            }
        }
        for key in [
            "HOME",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TMPDIR",
        ] {
            command.env(key, root);
        }
        if let Some(case) = control_case {
            command.arg("fixture").arg(&book).arg(case);
        } else {
            command.arg("desktop").arg(&book).args(["--port", "0"]);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut core = Self {
            process: command.spawn()?,
            port: 0,
            history: None,
        };
        let stdout = core.process.stdout.take().ok_or(FAILED)?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            if BufReader::new(stdout.take(8192))
                .read_line(&mut line)
                .is_ok()
            {
                let _ = tx.send(line);
            }
        });
        let hello: Value = serde_json::from_str(
            &rx.recv_timeout(Duration::from_secs(20))
                .map_err(|_| FAILED)?,
        )?;
        core.port = hello["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
            .ok_or(FAILED)?;
        // Windows temp roots can use 8.3 aliases. Compare the actual paths.
        let opened = Path::new(hello["root"].as_str().ok_or(FAILED)?);
        if !opened.is_absolute() || opened.canonicalize()? != book.canonicalize()? {
            return Err("candidate_ledger_mismatch".into());
        }
        if let Some(case) = control_case {
            core.history = serde_json::from_value(hello["history"].clone())?;
            if (case == "history") != core.history.is_some() {
                return Err(FAILED.into());
            }
        }
        Ok(core)
    }
    pub fn close(&mut self) -> Result<()> {
        drop(self.process.stdin.take());
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if let Some(status) = self.process.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(FAILED.into())
                };
            }
            thread::sleep(Duration::from_millis(25));
        }
        Err("candidate_shutdown_timeout".into())
    }
}
impl Drop for Core {
    fn drop(&mut self) {
        if self.process.stdin.is_some() {
            let _ = self.close();
        }
        if !matches!(self.process.try_wait(), Ok(Some(_))) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }
}
