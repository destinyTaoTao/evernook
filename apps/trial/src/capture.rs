//! No session discovery as a side effect of capture. Listing is a separate,
//! explicit command restricted to two dedicated dsh session subdirectories.
use crate::{
    runtime,
    trial::{Trial, read_file},
};
use evernook_host::sync_session;
use evernook_storage::{Result, external};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

fn selected(trial: &Trial, path: &Path) -> Result<PathBuf> {
    let base = trial.host.join("dsh/sessions");
    let path = external(path)?;
    let relative = path
        .strip_prefix(&base)
        .map_err(|_| "invalid_session_choice")?;
    if relative.components().count() != 3
        || !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        || !matches!(
            path.file_name().and_then(|s| s.to_str()),
            Some("session.v4.jsonl" | "session.v4.jsonl.zstd")
        )
        || !path.is_file()
    {
        return Err("invalid_session_choice".into());
    }
    Ok(path)
}

pub fn logs(trial: &Trial) -> Result<Value> {
    let root = external(&trial.host.join("dsh/sessions"))?;
    if !root.try_exists()? {
        return Ok(json!({"logs":[]}));
    }
    if root != trial.host.join("dsh/sessions") {
        return Err("unsafe_trial_sessions_path".into());
    }
    let mut files = Vec::new();
    for shard in fs::read_dir(root)? {
        let shard = shard?;
        if !shard.file_type()?.is_dir() {
            continue;
        }
        for session in fs::read_dir(shard.path())? {
            let session = session?;
            if !session.file_type()?.is_dir() {
                continue;
            }
            for name in ["session.v4.jsonl", "session.v4.jsonl.zstd"] {
                let path = session.path().join(name);
                if !path.try_exists()? {
                    continue;
                }
                let path = selected(trial, &path)?;
                let modified = path
                    .metadata()?
                    .modified()?
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map_err(|_| "invalid_timestamp")?
                    .as_secs();
                files.push((modified, path));
            }
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let rows = files
        .into_iter()
        .map(|(modified, path)| json!({"modified":modified,"path":path}))
        .collect::<Vec<_>>();
    Ok(json!({"logs":rows}))
}

fn display_token(trial: &Trial) -> Result<Option<PathBuf>> {
    // Only this trial's pointer opts in. Ignore desktop and global environment
    // variables; private and historical records never reach this branch.
    let pointer = trial.root.join("maneki-token-path.txt");
    if !pointer.try_exists()? {
        return Ok(None);
    }
    let raw = read_file(&pointer, 4096)?;
    let value = std::str::from_utf8(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))
        .map_err(|_| "invalid_maneki_pointer")?;
    if value.lines().count() != 1 {
        return Err("invalid_maneki_pointer".into());
    }
    let file = external(Path::new(value.trim()))?;
    if !file.is_file() {
        return Err("invalid_maneki_pointer".into());
    }
    Ok(Some(file))
}

pub fn capture(
    trial: &Trial,
    port: u16,
    log: &Path,
    privacy: Option<&str>,
    follow: bool,
) -> Result<Value> {
    let private = match privacy {
        Some("normal") => false,
        Some("private") => true,
        _ => return Err("invalid_privacy".into()),
    };
    let path = selected(trial, log)?;
    let writer = trial.client("capture", port)?;
    writer.call(
        "capture.receipt",
        &json!({"session":"trial-readiness","source":"check"}),
    )?;
    let normal = follow && !private;
    let token = if normal { display_token(trial)? } else { None };
    let _active = if normal {
        Some(runtime::normal_lock(trial, port)?)
    } else {
        None
    };
    if follow {
        eprintln!("正在从头跟读所选日志，按 Ctrl+C 停止。重选同一文件与级别可补读。");
        if token.is_some() {
            eprintln!("桌宠仅尝试展示后续新的普通答复。");
        }
    }
    sync_session(&writer, &path, private, follow, token.as_deref())
}
