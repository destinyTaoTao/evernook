//! Process locks indicate liveness only. A mode still requires an authenticated
//! capture receipt from the dedicated local service, never a guessed port.
use crate::trial::Trial;
use evernook_storage::{
    Result, create_private_file, id, verify_private_directory, verify_private_file,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    net::{Ipv4Addr, TcpListener},
    path::Path,
};

pub const PORT: u16 = 18766;
pub const MODES: [&str; 3] = ["off", "normal", "configured"];

fn open(path: &Path) -> Result<File> {
    verify_private_file(path)?;
    let f = OpenOptions::new().read(true).write(true).open(path)?;
    if f.metadata()?.len() != 0 {
        return Err("invalid_trial_state".into());
    }
    Ok(f)
}

fn locked(path: &Path) -> Result<bool> {
    let file = match open(path) {
        Ok(f) => f,
        Err(e) if e.0 == "not_found" => return Ok(false),
        Err(e) => return Err(e),
    };
    // Concurrent status readers must not count one another as owners.
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn reserve(path: &Path) -> Result<File> {
    let file = match create_private_file(path) {
        Ok(file) => file,
        Err(e) if e.0 == "already_exists" => open(path)?,
        Err(e) => return Err(e),
    };
    file.try_lock().map_err(|_| "trial_already_running")?;
    Ok(file)
}

pub fn web_lock(trial: &Trial, port: u16, mode: &str) -> Result<File> {
    if !MODES.contains(&mode) {
        return Err("invalid_processing".into());
    }
    reserve(&trial.host.join(format!("web-{port}-{mode}.lock")))
}

pub fn normal_lock(trial: &Trial, port: u16) -> Result<File> {
    // Reuse an idle slot. No log name, session ID, receipt or access key is stored.
    for item in fs::read_dir(&trial.host)? {
        let path = item?.path();
        if follower_path(&path, port) {
            match reserve(&path) {
                Err(e) if e.0 == "trial_already_running" => {}
                result => return result,
            }
        }
    }
    reserve(&trial.host.join(format!("normal-{port}-{}.lock", id())))
}

fn follower_path(path: &Path, port: u16) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(&format!("normal-{port}-")) && name.ends_with(".lock"))
}

fn web_status(trial: &Trial, port: u16) -> Result<&'static str> {
    let mut mode = None;
    for name in MODES {
        if locked(&trial.host.join(format!("web-{port}-{name}.lock")))?
            && mode.replace(name).is_some()
        {
            return Err("invalid_trial_state".into());
        }
    }
    if let Some(mode) = mode {
        trial.client("capture", port)?.call(
            "capture.receipt",
            &json!({"session":"trial-readiness","source":"check"}),
        )?;
        return Ok(mode);
    }
    Ok(if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
        "idle"
    } else {
        "occupied"
    })
}

pub fn status(trial: &Trial, port: u16) -> Result<Value> {
    verify_private_directory(&trial.host)?;
    let mut followers = 0;
    let mut seen = false;
    for item in fs::read_dir(&trial.host)? {
        let path = item?.path();
        if follower_path(&path, port) {
            seen = true;
            if locked(&path)? {
                followers += 1;
            }
        }
    }
    let state = if followers > 0 {
        "following"
    } else if seen {
        "stopped"
    } else {
        "never"
    };
    Ok(
        json!({"web":web_status(trial,port).unwrap_or("unknown"),"port":port,
        "normal_followers":followers,"normal_state":state}),
    )
}
