//! Read-only stdio MCP clients described by data. Formats were checked against
//! each host's documentation listed in `docs`; they only differ in the
//! wrapper around the server entry. Capture stays unsupported until a host
//! has a verified hook or submit integration.
use evernook_storage::Result;
use serde_json::json;

use super::{HostAdapter, McpLaunch, pretty};

/// Where the `evernook` stdio server entry sits in the host's settings file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// `{"mcpServers":{"evernook":{"command","args"}}}`
    McpServers,
    /// VS Code: `{"servers":{"evernook":{"type":"stdio","command","args"}}}`
    VsCodeServers,
    /// Zed: `{"context_servers":{"evernook":{"command","args","env"}}}`
    ZedContextServers,
    /// OpenClaw: `{"mcp":{"servers":{"evernook":{"command","args"}}}}`
    OpenClawServers,
}

pub struct JsonHost {
    pub id: &'static str,
    pub name: &'static str,
    pub file: &'static str,
    pub target: &'static str,
    pub shape: Shape,
    pub hint: &'static str,
    pub docs: &'static [&'static str],
}

impl HostAdapter for JsonHost {
    fn id(&self) -> &'static str {
        self.id
    }
    fn display_name(&self) -> &'static str {
        self.name
    }
    fn config_file(&self) -> &'static str {
        self.file
    }
    fn config_target(&self) -> &'static str {
        self.target
    }
    fn render_config(&self, mcp: &McpLaunch) -> Result<String> {
        let (command, args) = (&mcp.command, &mcp.args);
        pretty(&match self.shape {
            Shape::McpServers => json!({"mcpServers":{"evernook":mcp.stdio_entry()}}),
            Shape::VsCodeServers => json!({"servers":{"evernook":
                {"type":"stdio","command":command,"args":args}}}),
            Shape::ZedContextServers => json!({"context_servers":{"evernook":
                {"command":command,"args":args,"env":{}}}}),
            Shape::OpenClawServers => json!({"mcp":{"servers":{"evernook":mcp.stdio_entry()}}}),
        })
    }
    fn verify_hint(&self) -> &'static str {
        self.hint
    }
    fn docs(&self) -> &'static [&'static str] {
        self.docs
    }
}

pub(super) static CURSOR: JsonHost = JsonHost {
    id: "cursor",
    name: "Cursor",
    file: "mcp.json",
    target: "项目 .cursor/mcp.json 或 ~/.cursor/mcp.json",
    shape: Shape::McpServers,
    hint: "在 Cursor Settings › Tools & MCP 中确认 evernook 已启用，或在 Output › MCP Logs 查看启动错误。",
    docs: &["https://cursor.com/docs/context/mcp"],
};

pub(super) static WINDSURF: JsonHost = JsonHost {
    id: "windsurf",
    name: "Windsurf",
    file: "mcp_config.json",
    target: "~/.codeium/windsurf/mcp_config.json",
    shape: Shape::McpServers,
    hint: "在 Cascade 的 MCP 面板点刷新，确认 evernook 的四个只读工具可用。",
    docs: &["https://docs.windsurf.com/windsurf/cascade/mcp"],
};

pub(super) static VSCODE: JsonHost = JsonHost {
    id: "vscode",
    name: "VS Code / GitHub Copilot",
    file: "mcp.json",
    target: "工作区 .vscode/mcp.json，或用户配置的 mcp.json（MCP: Open User Configuration）",
    shape: Shape::VsCodeServers,
    hint: "运行 MCP: List Servers，确认 evernook 已启动并信任；在 Copilot Chat 的工具列表核对只读工具。",
    docs: &[
        "https://code.visualstudio.com/docs/copilot/customization/mcp-servers",
        "https://code.visualstudio.com/docs/copilot/reference/mcp-configuration",
    ],
};

pub(super) static CLINE: JsonHost = JsonHost {
    id: "cline",
    name: "Cline",
    file: "cline_mcp_settings.json",
    target: "Cline MCP Servers › Configure 打开的 cline_mcp_settings.json",
    shape: Shape::McpServers,
    hint: "在 Cline 的 MCP Servers 面板确认 evernook 为绿色；不要把工具加入 autoApprove。",
    docs: &["https://docs.cline.bot/mcp/configuring-mcp-servers"],
};

pub(super) static ROO: JsonHost = JsonHost {
    id: "roo",
    name: "Roo Code",
    file: "mcp.json",
    target: "项目 .roo/mcp.json，或全局 mcp_settings.json",
    shape: Shape::McpServers,
    hint: "在 Roo Code 的 MCP 设置页确认 evernook 已连接；不要把工具加入 alwaysAllow。",
    docs: &["https://docs.roocode.com/features/mcp/using-mcp-in-roo"],
};

pub(super) static CLAUDE_DESKTOP: JsonHost = JsonHost {
    id: "claude-desktop",
    name: "Claude Desktop",
    file: "claude_desktop_config.json",
    target: "Settings › Developer › Edit Config 打开的 claude_desktop_config.json",
    shape: Shape::McpServers,
    hint: "完全退出并重启 Claude Desktop，在对话的工具菜单核对 evernook。",
    docs: &["https://modelcontextprotocol.io/docs/develop/connect-local-servers"],
};

pub(super) static ZED: JsonHost = JsonHost {
    id: "zed",
    name: "Zed",
    file: "settings.json",
    target: "Zed settings.json 的 context_servers（zed: open settings file）",
    shape: Shape::ZedContextServers,
    hint: "在 Agent Panel 设置的 MCP Servers 中确认 evernook 指示灯为绿色。",
    docs: &["https://zed.dev/docs/ai/mcp"],
};

pub(super) static OPENCLAW: JsonHost = JsonHost {
    id: "openclaw",
    name: "OpenClaw",
    file: "openclaw.json",
    target: "~/.openclaw/openclaw.json 的 mcp.servers，或 openclaw mcp set evernook '<条目 JSON>'",
    shape: Shape::OpenClawServers,
    hint: "运行 openclaw mcp show evernook 与 openclaw mcp probe evernook 核对工具。",
    docs: &["https://docs.openclaw.ai/cli/mcp"],
};

pub(super) static GEMINI_CLI: JsonHost = JsonHost {
    id: "gemini-cli",
    name: "Gemini CLI",
    file: "settings.json",
    target: "项目 .gemini/settings.json 或 ~/.gemini/settings.json 的 mcpServers",
    shape: Shape::McpServers,
    hint: "重启 Gemini CLI 后运行 /mcp list，确认 evernook 为 Ready；保持 trust 为默认 false。",
    docs: &["https://geminicli.com/docs/tools/mcp-server/"],
};
