//! One opt-in foreground dsh process and the same service used by the CLI.
//! No shell, background launcher, live-account discovery or persistent grants.
use crate::{processing, runtime, trial::Trial};
use evernook::service::Service;
use evernook_host::{DSH_TRIAL_GUARD, Options, dsh_trial_config};
use evernook_storage::{Result, create_private_file, external, id, verify_private_directory};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

pub struct Artifact {
    pub path: PathBuf,
}

impl Artifact {
    pub fn new(trial: &Trial, name: &str, bytes: &[u8]) -> Result<Self> {
        let path = trial.host.join(format!("session-{}-{name}", id()));
        let mut output = create_private_file(&path)?;
        let artifact = Self { path };
        output.write_all(bytes)?;
        output.sync_all()?;
        Ok(artifact)
    }
}
impl Drop for Artifact {
    fn drop(&mut self) {
        if fs::remove_file(&self.path).is_err() {
            eprintln!("trial_file_cleanup_failed");
        }
    }
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.symlink_metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn sibling(names: &[&str]) -> Result<PathBuf> {
    let installed = env::current_exe()?;
    names
        .iter()
        .map(|name| installed.with_file_name(format!("{name}{}", env::consts::EXE_SUFFIX)))
        .find(|p| executable(p))
        .ok_or_else(|| "missing_sibling_executable".into())
}

pub fn delegate(trial: &Trial, op: &str, no_open: bool) -> Result<Value> {
    let mut command = Command::new(sibling(&["EverNookCore", "evernook"])?);
    command
        .arg(op)
        .arg(&trial.book.root)
        .env_remove("EVERNOOK_TOKEN");
    if op == "watch" {
        command.arg("--jobs");
        if no_open {
            command.arg("--no-open");
        }
    }
    if !command.status()?.success() {
        return Err("owner_command_failed".into());
    }
    Ok(Value::Null)
}

fn outside_trial(trial: &Trial, raw: Option<&str>) -> Result<PathBuf> {
    let path = external(Path::new(raw.ok_or("invalid_arguments")?))?;
    if !path.is_file() || path.canonicalize()?.starts_with(trial.root.canonicalize()?) {
        return Err("unsafe_trial_executable".into());
    }
    Ok(path)
}

fn host_command(
    trial: &Trial,
    node: &Path,
    entry: &Path,
    patch: &Path,
    no_open: bool,
) -> Result<Command> {
    verify_private_directory(&trial.host.join("workspace"))?;
    verify_private_directory(&trial.host.join("dsh"))?;
    let mut cmd = Command::new(node);
    cmd.current_dir(trial.host.join("workspace"))
        .env_clear()
        .stdin(Stdio::null());
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "ComSpec",
        "PATHEXT",
        "DEEPSEEK_API_KEY",
        "DEEPSEEK_BASE_URL",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        cmd.env(key, &trial.host);
    }
    cmd.env("DSH_HOME", trial.host.join("dsh"))
        .arg(entry)
        .args(["--profile", "web", "--patch"])
        .arg(patch)
        .args(["--host", "127.0.0.1", "--port", "0"]);
    if no_open {
        cmd.arg("--no-open");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Ok(cmd)
}

fn foreground(mut cmd: Command) -> Result<()> {
    let stopping = Arc::new(AtomicBool::new(false));
    let cancelled = stopping.clone();
    ctrlc::set_handler(move || cancelled.store(true, Ordering::Release))
        .map_err(|_| "signal_unavailable")?;
    let mut child = cmd.spawn()?;
    loop {
        if let Some(exit) = child.try_wait()? {
            return if exit.success() || stopping.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err("dsh_web_failed".into())
            };
        }
        if stopping.load(Ordering::Acquire) {
            if let Err(e) = child.kill()
                && e.kind() != io::ErrorKind::InvalidInput
            {
                return Err(e.into());
            }
            child.wait()?;
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub fn launch(trial: &Trial, opts: &Options<'_>) -> Result<Value> {
    let node = outside_trial(trial, opts.get("--node"))?;
    let entry = outside_trial(trial, opts.get("--dsh-entry"))?;
    if !executable(&node)
        || !matches!(
            entry.extension().and_then(|s| s.to_str()),
            Some("js" | "mjs" | "cjs")
        )
    {
        return Err("dsh_entry_unavailable".into());
    }
    let mcp = sibling(&["evernook-mcp"])?;
    let mode = opts.get("--processing").unwrap_or("off");
    let port = opts.port_or(runtime::PORT, true)?;
    let models = processing::reviewed(trial, mode)?;
    let service = Service::start(&trial.book, port, Arc::new(models))?;
    let port = service.port();
    trial
        .client("recall", port)?
        .call("memory_map", &json!({"budget":512}))?;
    let guard = Artifact::new(trial, "guard.mjs", DSH_TRIAL_GUARD.as_bytes())?;
    let patch = dsh_trial_config(&mcp, &guard.path, &trial.token_file("recall"), port)?;
    let config = Artifact::new(trial, "recall.json", &serde_json::to_vec(&patch)?)?;
    let cmd = host_command(
        trial,
        &node,
        &entry,
        &config.path,
        opts.get("--no-open").is_some(),
    )?;
    let _active = runtime::web_lock(trial, port, mode)?;
    eprintln!("本机记忆服务 127.0.0.1:{port}，本次整理模式 {mode}。dsh Web 对话由其模型回答。");
    eprintln!("尚未选择采集。使用 logs 查看本次试用的会话。按 Ctrl+C 停止 Web 和记忆服务。");
    foreground(cmd)?;
    Ok(Value::Null)
}
