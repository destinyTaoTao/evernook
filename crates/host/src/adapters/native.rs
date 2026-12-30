//! Hosts supported before the registry. Their output is pinned byte for byte
//! by `tests/adapters.rs`, so existing pairings never hit
//! `agent_profile_conflict` on reconnect.
use evernook_storage::Result;
use serde_json::{Value, json};

use super::{CaptureMode, HookLaunch, HostAdapter, McpLaunch, hook_document, pretty};

const HOOKS_AND_SUBMIT: &[CaptureMode] = &[CaptureMode::Hooks, CaptureMode::Submit];
const SUBMIT: &[CaptureMode] = &[CaptureMode::Submit];

fn mcp_servers(mcp: &McpLaunch) -> Result<String> {
    pretty(&json!({"mcpServers":{"evernook":mcp.stdio_entry()}}))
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

pub(super) struct Codex;
pub(super) static CODEX: Codex = Codex;

impl HostAdapter for Codex {
    fn id(&self) -> &'static str {
        "codex"
    }
    fn display_name(&self) -> &'static str {
        "Codex"
    }
    fn config_file(&self) -> &'static str {
        "config.toml"
    }
    fn config_target(&self) -> &'static str {
        "专用 CODEX_HOME 的 config.toml"
    }
    fn render_config(&self, mcp: &McpLaunch) -> Result<String> {
        Ok(format!(
            "[mcp_servers.evernook]\ncommand = {}\nargs = {}\n",
            json!(mcp.command),
            json!(mcp.args)
        ))
    }
    fn capture_modes(&self) -> &'static [CaptureMode] {
        HOOKS_AND_SUBMIT
    }
    fn hook_file(&self) -> Option<&'static str> {
        Some("hooks.json")
    }
    fn render_hooks(&self, hook: &HookLaunch) -> Result<Option<String>> {
        let command = shell_command(&[&hook.executable, "agent-hook", &hook.profile])?;
        let events = [("UserPromptSubmit", 8), ("Stop", 8), ("Interrupt", 3)];
        hook_document(&command, &events).map(Some)
    }
    fn hook_turn_field(&self) -> Option<&'static str> {
        Some("turn_id")
    }
    fn verify_hint(&self) -> &'static str {
        "codex mcp get evernook；启用采集后将 hooks.json 合入专用配置，在 /hooks 核对并信任。"
    }
    fn docs(&self) -> &'static [&'static str] {
        &[
            "https://developers.openai.com/codex/mcp/",
            "https://developers.openai.com/codex/hooks/",
        ]
    }
}

pub(super) struct Claude;
pub(super) static CLAUDE: Claude = Claude;

impl Claude {
    fn command(hook: &HookLaunch) -> Value {
        json!({"command":hook.executable,"args":["agent-hook",hook.profile]})
    }
}

impl HostAdapter for Claude {
    fn id(&self) -> &'static str {
        "claude"
    }
    fn display_name(&self) -> &'static str {
        "Claude Code"
    }
    fn config_file(&self) -> &'static str {
        ".mcp.json"
    }
    fn config_target(&self) -> &'static str {
        "项目 .mcp.json，或用 --mcp-config 指定"
    }
    fn render_config(&self, mcp: &McpLaunch) -> Result<String> {
        mcp_servers(mcp)
    }
    fn capture_modes(&self) -> &'static [CaptureMode] {
        HOOKS_AND_SUBMIT
    }
    fn hook_file(&self) -> Option<&'static str> {
        Some("settings.json")
    }
    /// `PreCompact` retries completed turns still queued from an outage
    /// before the host compacts its context. It never blocks compaction.
    fn render_hooks(&self, hook: &HookLaunch) -> Result<Option<String>> {
        let events = [
            ("UserPromptSubmit", 8),
            ("Stop", 8),
            ("StopFailure", 3),
            ("PreCompact", 8),
        ];
        hook_document(&Self::command(hook), &events).map(Some)
    }
    /// 0.6.2 and earlier generated the same hooks without `PreCompact`.
    fn legacy_hooks(&self, hook: &HookLaunch) -> Result<Vec<String>> {
        let events = [("UserPromptSubmit", 8), ("Stop", 8), ("StopFailure", 3)];
        Ok(vec![hook_document(&Self::command(hook), &events)?])
    }
    fn hook_turn_field(&self) -> Option<&'static str> {
        Some("prompt_id")
    }
    fn verify_hint(&self) -> &'static str {
        "在可信工作区运行 claude mcp get evernook；启用采集后用 --settings 加载 settings.json 中的钩子。"
    }
    fn docs(&self) -> &'static [&'static str] {
        &[
            "https://code.claude.com/docs/en/mcp",
            "https://code.claude.com/docs/en/hooks",
        ]
    }
}

pub(super) struct OpenCode;
pub(super) static OPENCODE: OpenCode = OpenCode;

impl HostAdapter for OpenCode {
    fn id(&self) -> &'static str {
        "opencode"
    }
    fn display_name(&self) -> &'static str {
        "OpenCode"
    }
    fn config_file(&self) -> &'static str {
        "opencode.json"
    }
    fn config_target(&self) -> &'static str {
        "opencode.json 的 mcp.servers"
    }
    fn render_config(&self, mcp: &McpLaunch) -> Result<String> {
        pretty(&json!({"mcp":{"servers":{"evernook":{"type":"local","command":mcp.words()}}}}))
    }
    fn capture_modes(&self) -> &'static [CaptureMode] {
        SUBMIT
    }
    fn verify_hint(&self) -> &'static str {
        "冷启动几秒后运行 opencode mcp list，检查 evernook connected；完整问答需要由宿主调用 agent-submit 提交。"
    }
    fn docs(&self) -> &'static [&'static str] {
        &["https://opencode.ai/docs/mcp-servers/"]
    }
}

pub(super) struct Generic;
pub(super) static GENERIC: Generic = Generic;

impl HostAdapter for Generic {
    fn id(&self) -> &'static str {
        "generic"
    }
    fn display_name(&self) -> &'static str {
        "通用 MCP"
    }
    fn config_file(&self) -> &'static str {
        "mcp.json"
    }
    fn config_target(&self) -> &'static str {
        "任意 stdio MCP 客户端的 mcpServers，或摘取 command 与 args"
    }
    fn render_config(&self, mcp: &McpLaunch) -> Result<String> {
        mcp_servers(mcp)
    }
    fn capture_modes(&self) -> &'static [CaptureMode] {
        SUBMIT
    }
    fn verify_hint(&self) -> &'static str {
        "在宿主内调用 memory_map 验证；完整问答需要由宿主调用 agent-submit 提交。"
    }
    fn docs(&self) -> &'static [&'static str] {
        &["https://modelcontextprotocol.io/docs/develop/connect-local-servers"]
    }
}
