//! Absolute tools, disposable home, no inherited provider or ledger settings.
use super::{Result, ensure};
use std::{
    ffi::OsStr,
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(super) fn tool(home: &Path, exe: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LANG", "en_US.UTF-8")
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for name in ["HOME", "CFFIXED_USER_HOME", "TMPDIR", "TEMP", "TMP"] {
        cmd.env(name, home);
    }
    cmd
}

// A child and its descendants share a fresh process group. Only signal a
// group while its leader is still our unreaped child. Never match by name.
pub(super) struct Owned(Child);

impl Owned {
    pub(super) fn spawn(cmd: &mut Command, reason: &str) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.spawn().map(Self).map_err(|_| reason.into())
    }

    pub(super) fn running(&mut self) -> Result<bool> {
        Ok(self.0.try_wait()?.is_none())
    }
    pub(super) fn id(&self) -> u32 {
        self.0.id()
    }

    pub(super) fn finish(&mut self, seconds: u64, reason: &str) -> Result<()> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait()? {
                return ensure(status.success(), reason);
            }
            if start.elapsed() >= Duration::from_secs(seconds) {
                return Err(format!("{reason}_timeout").into());
            }
            thread::sleep(Duration::from_millis(40));
        }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(None)) {
            return;
        }
        #[cfg(unix)]
        {
            use std::ffi::c_int;
            unsafe extern "C" {
                fn killpg(group: c_int, signal: c_int) -> c_int;
            }
            if let Ok(group) = c_int::try_from(self.0.id())
                && group > 1
            {
                // SAFETY: spawn() sets PGID to the spawned child's PID. While
                // unreaped, that PID cannot be recycled for another process.
                unsafe {
                    killpg(group, 9);
                }
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn run(cmd: &mut Command, seconds: u64, reason: &str) -> Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut child = Owned::spawn(cmd.stdout(Stdio::piped()), reason)?;
    let stream = child.0.stdout.take().ok_or("missing_stdout")?;
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let mut output = Vec::new();
        if stream.take(LIMIT + 1).read_to_end(&mut output).is_ok() && output.len() as u64 <= LIMIT {
            let _ = tx.send(output);
        }
    })?;
    child.finish(seconds, reason)?;
    rx.recv_timeout(Duration::from_secs(3))
        .map_err(|_| reason.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_child_cannot_hold_the_check_open() -> Result<()> {
        const MARKER: &str = "EVERNOOK_DMG_TIMEOUT_FIXTURE";
        if std::env::var(MARKER).as_deref() == Ok("synthetic") {
            thread::sleep(Duration::from_secs(20));
            return Ok(());
        }
        let temp = tempfile::tempdir()?;
        let mut cmd = tool(temp.path(), std::env::current_exe()?);
        cmd.env(MARKER, "synthetic")
            .arg("synthetic_child_cannot_hold_the_check_open");
        let result = run(&mut cmd, 1, "synthetic");
        assert_eq!(result.unwrap_err().0, "synthetic_timeout");
        Ok(())
    }
}
