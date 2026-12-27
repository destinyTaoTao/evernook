//! Keep all child I/O off the controlling thread. A process which never
//! reads stdin, forgets a newline or floods stderr must still be stoppable.
use super::{Result, ensure};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(15);
const FRAME: u64 = 1024 * 1024;

pub(super) struct Process {
    child: Child,
    input: Option<Sender<Value>>,
    replies: Receiver<Vec<u8>>,
    errors: Receiver<Vec<u8>>,
}

impl Drop for Process {
    fn drop(&mut self) {
        self.input.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Process {
    pub(super) fn start(home: &Path, exe: &Path, args: &[&str]) -> Result<Self> {
        let mut cmd = Command::new(exe);
        cmd.env_clear().current_dir(home).args(args);
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TMPDIR",
            "TEMP",
            "TMP",
        ] {
            cmd.env(key, home);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let root = std::env::var_os("SystemRoot").ok_or("missing_system_root")?;
            cmd.creation_flags(0x08000000)
                .env("SystemRoot", &root)
                .env("WINDIR", &root)
                .env("PATH", Path::new(&root).join("System32"));
        }
        #[cfg(not(windows))]
        cmd.env("PATH", "/usr/bin:/bin");
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "child_launch_failed")?;
        let mut input = child.stdin.take().expect("piped stdin");
        let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let stderr = child.stderr.take().expect("piped stderr");
        let (tx, rx) = mpsc::channel::<Value>();
        let (out_tx, replies) = mpsc::sync_channel(4);
        let (err_tx, errors) = mpsc::sync_channel(1);
        let process = Self {
            child,
            input: Some(tx),
            replies,
            errors,
        };
        thread::Builder::new().spawn(move || {
            for value in rx {
                if writeln!(input, "{value}")
                    .and_then(|_| input.flush())
                    .is_err()
                {
                    break;
                }
            }
        })?;
        thread::Builder::new().spawn(move || {
            loop {
                let mut frame = Vec::new();
                if output
                    .by_ref()
                    .take(FRAME)
                    .read_until(b'\n', &mut frame)
                    .is_err()
                    || frame.is_empty()
                {
                    break;
                }
                let invalid = !frame.ends_with(b"\n");
                if out_tx.send(frame).is_err() || invalid {
                    break;
                }
            }
        })?;
        thread::Builder::new().spawn(move || {
            let mut buf = Vec::new();
            if stderr.take(4096).read_to_end(&mut buf).is_ok() {
                let _ = err_tx.send(buf);
            }
        })?;
        Ok(process)
    }

    pub(super) fn send(&self, value: Value) -> Result<()> {
        self.input
            .as_ref()
            .ok_or("closed_pipe")?
            .send(value)
            .map_err(|_| "child_stopped".into())
    }

    pub(super) fn receive(&self) -> Result<Value> {
        let frame = self.replies.recv_timeout(TIMEOUT).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => "child_response_timeout",
            mpsc::RecvTimeoutError::Disconnected => "child_stopped",
        })?;
        ensure(frame.ends_with(b"\n"), "invalid_child_frame")?;
        serde_json::from_slice(&frame).map_err(|_| "invalid_child_json".into())
    }

    pub(super) fn request(&self, message: Value) -> Result<Value> {
        self.send(message)?;
        let reply = self.receive()?;
        ensure(
            reply.is_object() && reply["error"].is_null(),
            "child_request_failed",
        )?;
        Ok(reply)
    }

    pub(super) fn finish_reply(mut self) -> Result<Value> {
        self.input.take();
        let reply = self.receive()?;
        self.close(None)?;
        Ok(reply)
    }

    pub(super) fn close(mut self, expected_error: Option<&str>) -> Result<()> {
        self.input.take();
        let start = Instant::now();
        let status = loop {
            if let Some(s) = self.child.try_wait()? {
                break s;
            }
            ensure(start.elapsed() < TIMEOUT, "child_exit_timeout")?;
            thread::sleep(Duration::from_millis(20));
        };
        let err = self
            .errors
            .recv_timeout(TIMEOUT)
            .map_err(|_| "child_stderr_timeout")?;
        ensure(
            status.success() == expected_error.is_none()
                && match expected_error {
                    Some(reason) => {
                        std::str::from_utf8(&err).is_ok_and(|line| line.trim() == reason)
                    }
                    None => err.is_empty(),
                },
            "unclean_child_exit",
        )?;
        ensure(
            matches!(
                self.replies.recv_timeout(TIMEOUT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ),
            "unexpected_child_output",
        )
    }

    pub(super) fn interrupt(mut self) -> Result<()> {
        self.child.kill()?;
        ensure(!self.child.wait()?.success(), "unexpected_clean_exit")
    }
}
