//! The one-shot dsh process gets its own private home, a guarded text-only
//! overlay and no EverNook credential. The prompt travels on stdin only.
use evernook_storage::{Result, bounded_text, provision_private_directory, write_private};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read, Write},
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const FAILED: &str = "dsh_turn_failed";
const INCOMPLETE: &str = "dsh_turn_not_completed";
const MARKER: &str = "evernook:text-only-ready";
const GUARD: &str = r#"
export const name = "evernook-text-only";
export const inject = ["tools"];
export function apply(ctx) {
  ctx.tools.guard(() => ({ reason: "EverNook text-only pilot", code: "EVERNOOK_TEXT_ONLY" }));
  process.stderr.write("evernook:text-only-ready\n");
}
"#;

#[derive(Debug)]
pub struct HeadlessReply {
    pub text: String,
    /// Total (input, output) tokens, only when every step reported both counts.
    pub usage: Option<(u64, u64)>,
}

/// Prepare an isolated headless host. A caller must explicitly opt in to
/// passing a provider key. HOME and temporary files are local to this run.
pub fn dsh_command(entry: &Path, root: &Path) -> Result<Command> {
    if !entry.is_absolute() || !entry.is_file() {
        return Err("dsh_entry_unavailable".into());
    }
    evernook_storage::verify_private_directory(root)?;
    let mut command = Command::new("node");
    command.current_dir(root).env_clear();
    for name in ["PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT"] {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
    for name in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        command.env(name, root);
    }
    command.env("DSH_HOME", root.join("dsh-home")).arg(entry);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    Ok(command)
}

pub fn run_headless(entry: &Path, prompt: &str, timeout: Duration) -> Result<HeadlessReply> {
    if !entry.is_absolute() || !entry.is_file() {
        return Err("dsh_entry_unavailable".into());
    }
    let key = env::var_os("DEEPSEEK_API_KEY")
        .filter(|key| !key.is_empty())
        .ok_or("dsh_model_key_required")?;
    let directory = tempfile::Builder::new()
        .prefix("evernook-dsh-pilot-")
        .tempdir()?;
    let root = directory.path().join("pilot");
    provision_private_directory(&root)?;
    let home = root.join("dsh-home");
    provision_private_directory(&home)?;
    let plugin = root.join("guard.mjs");
    let overlay = root.join("overlay.json");
    write_private(&plugin, GUARD.as_bytes())?;
    let name = plugin.to_str().ok_or(FAILED)?.replace('\\', "/");
    let patch = json!([{"insert":[{"id":"evernook-text-only","name":name}]}]);
    write_private(&overlay, &serde_json::to_vec(&patch)?)?;
    let mut command = dsh_command(entry, &root)?;
    command
        .env("DEEPSEEK_API_KEY", key)
        .args(["--profile", "headless", "--patch"])
        .arg(overlay)
        .args([
            "--permission-mode",
            "read-only",
            "--approval-policy",
            "never",
            "--json",
            "-",
        ]);
    let result = execute_dsh(&mut command, prompt, timeout).map_err(|_| FAILED)?;
    parse_reply(result.status.success(), &result.stdout, &result.stderr)
}

fn drain(stream: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn check_output(command: &Command, data: Output) -> io::Result<Output> {
    for (name, value) in command.get_envs() {
        if name == "DEEPSEEK_API_KEY"
            && let Some(key) = value.and_then(|v| v.to_str()).filter(|v| !v.is_empty())
            && [&data.stdout, &data.stderr]
                .iter()
                .any(|stream| stream.windows(key.len()).any(|part| part == key.as_bytes()))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(data)
}

/// Bound input, both output pipes and elapsed time. Only the caller knows the
/// guard protocol and which of the returned events can enter a report.
pub fn execute_dsh(command: &mut Command, prompt: &str, timeout: Duration) -> io::Result<Output> {
    if prompt.len() > 1024 * 1024 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let start = Instant::now();
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    // Drain both pipes while writing the prompt. A blocked pipe must never
    // extend the deadline or write a request into a log on failure.
    let data = prompt.as_bytes().to_vec();
    let sent = thread::spawn(move || stdin.write_all(&data));
    let output = thread::spawn(move || drain(stdout, 8 * 1024 * 1024));
    let errors = thread::spawn(move || drain(stderr, 1024 * 1024));
    loop {
        match child.try_wait() {
            Ok(Some(status))
                if sent.is_finished() && output.is_finished() && errors.is_finished() =>
            {
                let failed = |_| io::ErrorKind::Other;
                sent.join().map_err(failed)??;
                return check_output(
                    command,
                    Output {
                        status,
                        stdout: output.join().map_err(failed)??,
                        stderr: errors.join().map_err(failed)??,
                    },
                );
            }
            Ok(_) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
    }
}

fn add_usage((input, output): (u64, u64), step: &Value) -> Option<(u64, u64)> {
    Some((
        input.checked_add(step["inputTokens"].as_u64()?)?,
        output.checked_add(step["outputTokens"].as_u64()?)?,
    ))
}

fn parse_reply(success: bool, stdout: &[u8], stderr: &[u8]) -> Result<HeadlessReply> {
    if !stderr
        .windows(MARKER.len())
        .any(|part| part == MARKER.as_bytes())
    {
        return Err("dsh_tool_guard_unavailable".into());
    }
    if !success {
        return Err(FAILED.into());
    }
    let mut last = None;
    let mut counted = false;
    let mut usage = Some((0, 0));
    for line in stdout
        .split(|b| *b == b'\n')
        .filter(|line| line.starts_with(b"{"))
    {
        let event: Value = serde_json::from_slice(line).map_err(|_| FAILED)?;
        match event["type"].as_str() {
            Some("tool_call" | "tool_result") => return Err("dsh_unexpected_tool_turn".into()),
            Some("status") if event["phase"] == "step_end" => {
                counted = true;
                usage = usage.and_then(|counts| add_usage(counts, &event["usage"]));
            }
            _ => {}
        }
        last = Some(event);
    }
    let event = last.ok_or(FAILED)?;
    if event["type"] != "final" || event["reason"]["kind"] != "completed" {
        return Err(INCOMPLETE.into());
    }
    let answer = event["text"].as_str().ok_or(INCOMPLETE)?;
    bounded_text(answer, 64 * 1024, false)?;
    Ok(HeadlessReply {
        text: answer.to_owned(),
        usage: usage.filter(|_| counted),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unprotected_tool_and_incomplete_turns_and_partial_usage() {
        let finished = json!({"type":"final","reason":{"kind":"completed"},"text":"ok"});
        let counted =
            json!({"type":"status","phase":"step_end","usage":{"inputTokens":7,"outputTokens":2}});
        let missing = json!({"type":"status","phase":"step_end"});
        let reply = |records: &[Value]| {
            let lines = records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            parse_reply(true, lines.as_bytes(), MARKER.as_bytes())
        };
        assert_eq!(
            reply(&[counted.clone(), counted.clone(), finished.clone()])
                .unwrap()
                .usage,
            Some((14, 4))
        );
        assert_eq!(
            reply(&[counted, missing, finished.clone()]).unwrap().usage,
            None
        );
        assert_eq!(reply(std::slice::from_ref(&finished)).unwrap().usage, None);
        assert_eq!(
            parse_reply(true, finished.to_string().as_bytes(), b"")
                .unwrap_err()
                .0,
            "dsh_tool_guard_unavailable"
        );
        assert_eq!(
            reply(&[json!({"type":"tool_call"}), finished])
                .unwrap_err()
                .0,
            "dsh_unexpected_tool_turn"
        );
        assert_eq!(
            reply(&[json!({"type":"final","reason":{"kind":"aborted"}})])
                .unwrap_err()
                .0,
            INCOMPLETE
        );
    }
}
