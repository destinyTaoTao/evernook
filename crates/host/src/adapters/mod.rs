//! Host adapter registry.
//!
//! An adapter only renders owner-only snippets into a pairing folder. None of
//! them reads, merges or edits a host's own settings. Supporting another agent
//! means adding one [`HostAdapter`] (or one [`JsonHost`] entry for a plain
//! stdio MCP client) to [`ADAPTERS`]. Every snippet is read-only MCP unless the
//! owner explicitly enables capture for a host that declares a capture mode.
use std::path::Path;

use evernook_storage::Result;
use serde_json::{Value, json};

mod dsh;
mod json_hosts;
mod native;

pub use dsh::DSH_TRIAL_GUARD;
pub(crate) use dsh::trial as dsh_trial;
pub use json_hosts::{JsonHost, Shape};

/// A file name inside the pairing folder and its full contents.
pub type Snippet = (&'static str, String);

/// How a host can hand completed turns to EverNook after the owner opts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    /// The host runs `agent-hook` on its prompt and stop events.
    Hooks,
    /// The integrator calls `agent-submit` with one completed turn.
    Submit,
    /// EverNook follows one explicitly selected host log (`agent-sync`).
    LogSync,
}

impl CaptureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hooks => "hooks",
            Self::Submit => "submit",
            Self::LogSync => "log_sync",
        }
    }
}

pub(crate) fn path_text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| "unsupported_hook_path".into())
}

pub(crate) fn pretty(value: &Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)? + "\n")
}

/// Launch line of the read-only stdio MCP server for one pairing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpLaunch {
    pub command: String,
    pub args: Vec<String>,
}

impl McpLaunch {
    /// Only the `recall` token file path is ever written, never a token.
    pub fn new(executable: &Path, token_file: &Path, port: u16) -> Result<Self> {
        if port == 0 {
            return Err("invalid_port".into());
        }
        let command = path_text(executable)?.to_owned();
        let token_file = path_text(token_file)?;
        let args = [
            "mcp",
            "--compact",
            "--matched-profiles",
            "--port",
            &port.to_string(),
            "--token-file",
            token_file,
        ]
        .map(str::to_owned)
        .to_vec();
        Ok(Self { command, args })
    }

    /// `{"command": ..., "args": [...]}`, the common stdio server entry.
    pub fn stdio_entry(&self) -> Value {
        json!({"command":self.command,"args":self.args})
    }

    /// The command and its arguments as one array.
    pub fn words(&self) -> Value {
        let mut words = vec![self.command.as_str()];
        words.extend(self.args.iter().map(String::as_str));
        json!(words)
    }
}

/// The capture hook calls the core executable with the pairing folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookLaunch {
    pub executable: String,
    pub profile: String,
}

impl HookLaunch {
    pub fn new(executable: &Path, profile: &Path) -> Result<Self> {
        Ok(Self {
            executable: path_text(executable)?.to_owned(),
            profile: path_text(profile)?.to_owned(),
        })
    }
}

/// One hook entry per event; `timeout` is in seconds.
pub(crate) fn hook_document(command: &Value, events: &[(&str, u64)]) -> Result<String> {
    let mut hooks = json!({});
    for (name, timeout) in events {
        let mut hook = command.clone();
        hook["type"] = json!("command");
        hook["timeout"] = json!(timeout);
        hooks[*name] = json!([{ "hooks": [hook] }]);
    }
    pretty(&json!({ "hooks": hooks }))
}

/// A host EverNook can generate a pairing for.
pub trait HostAdapter: Sync {
    /// Stable identifier stored in `profile.json` and used as default entry.
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    /// File name of the read-only MCP snippet inside the pairing folder.
    fn config_file(&self) -> &'static str;
    /// Where the owner merges the snippet. Documentation only.
    fn config_target(&self) -> &'static str;
    fn render_config(&self, mcp: &McpLaunch) -> Result<String>;
    /// Empty means the adapter is read-only and refuses capture.
    fn capture_modes(&self) -> &'static [CaptureMode] {
        &[]
    }
    fn supports(&self, mode: CaptureMode) -> bool {
        self.capture_modes().contains(&mode)
    }
    /// File name of the capture hook snippet, when the host has hooks.
    fn hook_file(&self) -> Option<&'static str> {
        None
    }
    /// Rendered only after the owner enables capture.
    fn render_hooks(&self, _hook: &HookLaunch) -> Result<Option<String>> {
        Ok(None)
    }
    /// Earlier generated hook files that a reconnect still accepts unchanged.
    fn legacy_hooks(&self, _hook: &HookLaunch) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    /// Event field that pairs a prompt with its completed turn.
    fn hook_turn_field(&self) -> Option<&'static str> {
        None
    }
    /// Extra files generated next to the MCP snippet, never listed as merge
    /// snippets (for example the dsh trial patch and its guard).
    fn companions(&self, _executable: &Path, _folder: &Path, _port: u16) -> Result<Vec<Snippet>> {
        Ok(Vec::new())
    }
    /// Extra string fields returned by `connect`, not stored in `profile.json`.
    fn profile_fields(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    /// How the owner checks that the host actually loaded the server.
    fn verify_hint(&self) -> &'static str;
    /// Host documentation used to verify the snippet format.
    fn docs(&self) -> &'static [&'static str];
}

/// Registry order is the presentation order. The first five predate the
/// registry and must keep generating byte-identical files.
pub static ADAPTERS: [&dyn HostAdapter; 14] = [
    &native::CODEX,
    &native::CLAUDE,
    &native::OPENCODE,
    &dsh::DSH,
    &native::GENERIC,
    &json_hosts::CURSOR,
    &json_hosts::WINDSURF,
    &json_hosts::VSCODE,
    &json_hosts::CLINE,
    &json_hosts::ROO,
    &json_hosts::CLAUDE_DESKTOP,
    &json_hosts::ZED,
    &json_hosts::OPENCLAW,
    &json_hosts::GEMINI_CLI,
];

pub fn all() -> &'static [&'static dyn HostAdapter] {
    &ADAPTERS
}

pub fn find(id: &str) -> Option<&'static dyn HostAdapter> {
    ADAPTERS.iter().copied().find(|a| a.id() == id)
}

/// A machine-readable host list for desktop and CLI pickers.
pub fn catalog() -> Value {
    Value::Array(
        ADAPTERS
            .iter()
            .map(|a| {
                json!({
                    "id": a.id(),
                    "name": a.display_name(),
                    "file": a.config_file(),
                    "target": a.config_target(),
                    "capture": a.capture_modes().iter().map(|m| m.as_str()).collect::<Vec<_>>(),
                    "hooks": a.hook_file(),
                    "hint": a.verify_hint(),
                    "docs": a.docs(),
                })
            })
            .collect(),
    )
}
