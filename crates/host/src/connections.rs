//! Generate owner-only snippets, never inspect or modify host settings.
use std::{
    env,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use evernook_storage::{
    Ledger, Result, authorize, create_private_file, external, pair_in, provision_private_directory,
    verify_private_directory, verify_private_file,
};
use rusqlite::Connection;
use serde_json::{Value, json};

pub const DSH_TRIAL_GUARD: &str = include_str!("../../../examples/dsh_trial_guard.mjs");
const PROFILE_CONFLICT: &str = "agent_profile_conflict";
const PAIRING_CONFLICT: &str = "pairing_conflict";

pub(crate) fn valid_host(host: &str) -> bool {
    matches!(host, "codex" | "claude" | "opencode" | "generic" | "dsh")
}

pub(crate) fn valid_entry(entry: &str) -> bool {
    (1..=48).contains(&entry.len())
        && entry.as_bytes()[0].is_ascii_alphanumeric()
        && entry
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

pub(crate) fn read_private(path: &Path, max: usize) -> Result<String> {
    verify_private_file(path)?;
    let mut text = String::new();
    File::open(path)?
        .take(max as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > max {
        return Err("invalid_agent_profile".into());
    }
    Ok(text)
}

fn credential(db: &Connection, folder: &Path, entry: &str, scope: &str) -> Result<Option<String>> {
    let path = folder.join(format!("{scope}.token"));
    if path.try_exists()? {
        let token = read_private(&path, 128)?;
        let existing = authorize(db, &token, scope).map_err(|_| PAIRING_CONFLICT)?;
        if existing.entry != entry || existing.scopes.len() != 1 {
            return Err(PAIRING_CONFLICT.into());
        }
        return Ok(None);
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM clients WHERE entry=?)",
        [entry],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(PAIRING_CONFLICT.into());
    }
    Ok(Some(pair_in(db, entry, &[scope])?))
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| "unsupported_hook_path".into())
}

fn mcp_args(token_file: &Path, port: u16) -> Result<Value> {
    if port == 0 {
        return Err("invalid_port".into());
    }
    Ok(json!([
        "mcp",
        "--compact",
        "--matched-profiles",
        "--port",
        port.to_string(),
        "--token-file",
        path_text(token_file)?
    ]))
}

fn dsh_server(executable: &Path, token_file: &Path, port: u16) -> Result<Value> {
    Ok(
        json!({"id":"evernook-recall","name":"@deepseek-ai/dsh-mcp-client",
        "config":{"serverName":"evernook","transport":"stdio","failOnStartupError":true,
            "command":path_text(executable)?,"args":mcp_args(token_file,port)?}}),
    )
}

fn mcp_executable(core: &Path) -> PathBuf {
    let sibling = core.with_file_name(format!("evernook-mcp{}", env::consts::EXE_SUFFIX));
    let Ok(metadata) = sibling.symlink_metadata() else {
        return core.to_owned();
    };
    if !metadata.is_file() {
        return core.to_owned();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return core.to_owned();
        }
    }
    sibling
}

/// The dedicated trial adds the per-turn tool guard. The generic Web profile
/// deliberately leaves the host's other tools alone.
pub fn dsh_trial_config(
    executable: &Path,
    guard: &Path,
    token_file: &Path,
    port: u16,
) -> Result<Value> {
    if !executable.is_absolute() || executable.file_name().is_none() {
        return Err("absolute_runtime_path_required".into());
    }
    trial(&mcp_executable(executable), guard, token_file, port)
}

fn trial(executable: &Path, guard: &Path, token_file: &Path, port: u16) -> Result<Value> {
    if [executable, guard, token_file]
        .iter()
        .any(|p| !p.is_absolute())
    {
        return Err("absolute_runtime_path_required".into());
    }
    Ok(
        json!([{"insert":[{"id":"trial-text-tools","name":path_text(guard)?.replace('\\',"/")},
        dsh_server(executable,token_file,port)?]}]),
    )
}

fn pretty(value: &Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)? + "\n")
}

type Snippet = (&'static str, String);

fn config(exe: &Path, folder: &Path, host: &str, port: u16) -> Result<Snippet> {
    let command = path_text(exe)?;
    let token = folder.join("recall.token");
    let args = mcp_args(&token, port)?;
    let snippet = match host {
        "codex" => (
            "config.toml",
            format!(
                "[mcp_servers.evernook]\ncommand = {}\nargs = {args}\n",
                json!(command)
            ),
        ),
        "opencode" => {
            let mut words = vec![json!(command)];
            words.extend_from_slice(args.as_array().unwrap());
            (
                "opencode.json",
                pretty(&json!({"mcp":{"servers":{"evernook":{"type":"local","command":words}}}}))?,
            )
        }
        "dsh" => (
            "dsh.json",
            pretty(&json!([{"insert":[dsh_server(exe,&token,port)?]}]))?,
        ),
        _ => (
            if host == "claude" {
                ".mcp.json"
            } else {
                "mcp.json"
            },
            pretty(&json!({"mcpServers":{"evernook":{"command":command,"args":args}}}))?,
        ),
    };
    Ok(snippet)
}

#[cfg(windows)]
fn shell_command(words: &[&str]) -> Result<Value> {
    if words
        .iter()
        .any(|word| word.contains(['"', '$', '%', '!', '\x60', '\r', '\n']))
    {
        return Err("unsupported_hook_path".into());
    }
    let line = words
        .iter()
        .map(|w| format!("\"{}\"", w.replace('\\', "/")))
        .collect::<Vec<_>>()
        .join(" ");
    Ok(json!({"command":line,"commandWindows":format!("& {line}")}))
}

#[cfg(not(windows))]
fn shell_command(words: &[&str]) -> Result<Value> {
    let line = words
        .iter()
        .map(|w| {
            if w.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
            {
                (*w).to_owned()
            } else {
                format!("'{}'", w.replace('\'', "'\"'\"'"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    Ok(json!({"command":line}))
}

fn hooks(exe: &Path, folder: &Path, host: &str) -> Result<Option<Snippet>> {
    let exe = path_text(exe)?;
    let folder = path_text(folder)?;
    let (file, cancel, command) = match host {
        "codex" => (
            "hooks.json",
            "Interrupt",
            shell_command(&[exe, "agent-hook", folder])?,
        ),
        "claude" => (
            "settings.json",
            "StopFailure",
            json!({"command":exe,"args":["agent-hook",folder]}),
        ),
        _ => return Ok(None),
    };
    let mut hooks = json!({});
    for name in ["UserPromptSubmit", "Stop", cancel] {
        let mut hook = command.clone();
        hook["type"] = json!("command");
        hook["timeout"] = json!(if name == cancel { 3 } else { 8 });
        hooks[name] = json!([{"hooks":[hook]}]);
    }
    Ok(Some((file, pretty(&json!({"hooks":hooks}))?)))
}

fn matches_snippet(file: &str, body: &str, expected: &str) -> bool {
    let body = body.replace("\r\n", "\n");
    let expected = expected.replace("\r\n", "\n");
    if body == expected {
        return true;
    }
    // 0.5.x wrote JSON keys in Python insertion order. Accept that order and
    // line-ending differences without silently accepting duplicate keys.
    let count = |s: &str| s.bytes().filter(|b| !b.is_ascii_whitespace()).count();
    file.ends_with(".json")
        && count(&body) == count(&expected)
        && serde_json::from_str::<Value>(&body)
            .is_ok_and(|v| Ok(v) == serde_json::from_str::<Value>(&expected).map_err(|_| ()))
}

/// Empty capture means "reuse the current setting". Explicit off never
/// downgrades a previously enabled profile or silently retains write access.
pub fn connect(
    ledger: &Ledger,
    host: &str,
    name: Option<&str>,
    port: u16,
    capture: &str,
) -> Result<Value> {
    if !valid_host(host) {
        return Err("invalid_host".into());
    }
    let entry = name.unwrap_or(host);
    if !valid_entry(entry) {
        return Err("invalid_identifier".into());
    }
    if port == 0 {
        return Err("invalid_port".into());
    }
    if !matches!(capture, "" | "off" | "normal" | "private") {
        return Err("invalid_privacy".into());
    }
    let exe = env::current_exe()?;
    let mcp = mcp_executable(&exe);
    let folder = external(&ledger.root.join(format!("agent-{entry}")))?;
    if !folder.try_exists()? {
        provision_private_directory(&folder)?;
    }
    verify_private_directory(&folder)?;
    let settings = folder.join("capture.json");
    let token_file = folder.join("capture.token");
    let mut profile = json!({"host":host,"entry":entry,"port":port});
    ledger.write(|db| {
        let mut mode = if capture.is_empty() { "off" } else { capture };
        if settings.try_exists()? || token_file.try_exists()? {
            if !settings.is_file() || !token_file.is_file() {
                return Err(PROFILE_CONFLICT.into());
            }
            let saved: Value = serde_json::from_str(&read_private(&settings, 4096)?)
                .map_err(|_| PROFILE_CONFLICT)?;
            let existing = match saved["privacy"].as_str() {
                Some("normal") => "normal",
                Some("private") => "private",
                _ => return Err(PROFILE_CONFLICT.into()),
            };
            match capture {
                "off" => return Err("capture_already_enabled".into()),
                "" => mode = existing,
                other if other != existing => return Err(PROFILE_CONFLICT.into()),
                _ => {}
            }
        }
        let mut files = vec![config(&mcp, &folder, host, port)?];
        // An upgrade may add the lightweight executable next to the core.
        // Existing core-based snippets still work and are never overwritten.
        let mut legacy = Vec::new();
        if mcp != exe {
            legacy.push(config(&exe, &folder, host, port)?);
        }
        if mode != "off"
            && let Some(hooks) = hooks(&exe, &folder, host)?
        {
            files.push(hooks);
        }
        let snippets: Vec<_> = files.iter().map(|(name, _)| *name).collect();
        files.push(("profile.json", profile.to_string()));
        if mode != "off" {
            files.push(("capture.json", json!({"privacy":mode}).to_string()));
        }
        if host == "dsh" {
            let trial_file = |command: &Path| -> Result<Snippet> {
                let patch = trial(
                    command,
                    &folder.join("dsh_trial_guard.mjs"),
                    &folder.join("recall.token"),
                    port,
                )?;
                Ok(("dsh-trial.json", pretty(&patch)?))
            };
            files.push(trial_file(&mcp)?);
            if mcp != exe {
                legacy.push(trial_file(&exe)?);
            }
            files.push(("dsh_trial_guard.mjs", DSH_TRIAL_GUARD.to_owned()));
            profile["trial"] = json!("dsh-trial.json");
        }
        let mut new = Vec::new();
        for (file, body) in files {
            let path = folder.join(file);
            if !path.try_exists()? {
                new.push((file, body));
            } else {
                let actual = read_private(&path, 256 * 1024)?;
                if !matches_snippet(file, &actual, &body)
                    && !legacy
                        .iter()
                        .any(|(name, old)| *name == file && matches_snippet(file, &actual, old))
                {
                    return Err(PROFILE_CONFLICT.into());
                }
            }
        }
        if let Some(token) = credential(db, &folder, &format!("{entry}.recall"), "recall")? {
            new.push(("recall.token", token));
        }
        if mode != "off"
            && let Some(token) = credential(db, &folder, entry, "capture")?
        {
            new.push(("capture.token", token));
        }
        for (file, body) in new {
            let mut handle = create_private_file(&folder.join(file))?;
            handle.write_all(body.as_bytes())?;
            handle.sync_all()?;
        }
        profile["capture"] = json!(mode);
        profile["profile"] = json!(path_text(&folder)?);
        profile["files"] = json!(snippets);
        Ok(profile)
    })
}
