//! Host adapter registry: pinned output for hosts that predate it, snapshots
//! for new hosts, enumeration, and capture opt-in gating.
use evernook_host::{
    Agent,
    adapters::{self, CaptureMode, HookLaunch, HostAdapter, McpLaunch},
    connect, serve,
};
use evernook_storage::{Ledger, authorize};
use serde_json::Value;
use std::{collections::HashSet, fs, path::Path};

const MCP: &str = "/opt/Ever Nook/核心/evernook-mcp";
const CORE: &str = "/opt/Ever Nook/核心/evernook";

fn adapter(id: &str) -> &'static dyn HostAdapter {
    adapters::find(id).unwrap()
}

fn launch(host: &str) -> McpLaunch {
    let token = format!("/opt/book/agent-{host}/recall.token");
    McpLaunch::new(Path::new(MCP), Path::new(&token), 18765).unwrap()
}

fn hook(host: &str) -> HookLaunch {
    HookLaunch::new(
        Path::new(CORE),
        Path::new(&format!("/opt/book/agent-{host}")),
    )
    .unwrap()
}

fn lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Captured from the pre-registry generator. Any change here breaks
/// reconnecting an existing pairing with `agent_profile_conflict`.
#[test]
fn existing_hosts_render_byte_identical_snippets() {
    let golden = [
        ("codex", include_str!("golden/codex.config.toml")),
        ("claude", include_str!("golden/claude.mcp.json")),
        ("opencode", include_str!("golden/opencode.opencode.json")),
        ("dsh", include_str!("golden/dsh.dsh.json")),
        ("generic", include_str!("golden/generic.mcp.json")),
    ];
    for (host, expected) in golden {
        let rendered = adapter(host).render_config(&launch(host)).unwrap();
        assert_eq!(rendered, lf(expected), "{host}");
    }
    #[cfg(windows)]
    let codex = include_str!("golden/codex.windows.hooks.json");
    #[cfg(not(windows))]
    let codex = include_str!("golden/codex.unix.hooks.json");
    let rendered = adapter("codex").render_hooks(&hook("codex")).unwrap();
    assert_eq!(rendered.unwrap(), lf(codex));
    assert!(
        adapter("codex")
            .legacy_hooks(&hook("codex"))
            .unwrap()
            .is_empty()
    );
    let legacy = adapter("claude").legacy_hooks(&hook("claude")).unwrap();
    assert_eq!(
        legacy,
        [lf(include_str!("golden/claude.legacy.settings.json"))]
    );
}

#[cfg(windows)]
#[test]
fn dsh_trial_patch_is_unchanged() {
    let patch = evernook_host::dsh_trial_config(
        Path::new("C:/Ever Nook/核心/evernook-mcp.exe"),
        Path::new("C:/book/agent-dsh/dsh_trial_guard.mjs"),
        Path::new("C:/book/agent-dsh/recall.token"),
        18765,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_string_pretty(&patch).unwrap() + "\n",
        lf(include_str!("golden/dsh.windows.dsh-trial.json"))
    );
}

#[test]
fn claude_capture_adds_only_a_pre_compact_hook() {
    let claude = adapter("claude");
    let current: Value =
        serde_json::from_str(&claude.render_hooks(&hook("claude")).unwrap().unwrap()).unwrap();
    let mut legacy: Value =
        serde_json::from_str(&claude.legacy_hooks(&hook("claude")).unwrap()[0]).unwrap();
    let compact = &current["hooks"]["PreCompact"][0]["hooks"][0];
    assert_eq!(compact["command"], CORE);
    assert_eq!(
        compact["args"],
        serde_json::json!(["agent-hook", "/opt/book/agent-claude"])
    );
    assert_eq!(compact["timeout"], 8);
    assert!(current["hooks"]["PreCompact"][0].get("matcher").is_none());
    legacy["hooks"]["PreCompact"] = current["hooks"]["PreCompact"].clone();
    assert_eq!(current, legacy);
}

fn mcp_servers(host: &str) -> String {
    format!(
        r#"{{
  "mcpServers": {{
    "evernook": {{
      "args": [
        "mcp",
        "--compact",
        "--matched-profiles",
        "--port",
        "18765",
        "--token-file",
        "/opt/book/agent-{host}/recall.token"
      ],
      "command": "/opt/Ever Nook/核心/evernook-mcp"
    }}
  }}
}}
"#
    )
}

#[test]
fn new_hosts_render_their_documented_shapes() {
    for host in [
        "cursor",
        "windsurf",
        "cline",
        "roo",
        "claude-desktop",
        "gemini-cli",
    ] {
        let rendered = adapter(host).render_config(&launch(host)).unwrap();
        assert_eq!(rendered, mcp_servers(host), "{host}");
    }
    assert_eq!(
        adapter("vscode").render_config(&launch("vscode")).unwrap(),
        r#"{
  "servers": {
    "evernook": {
      "args": [
        "mcp",
        "--compact",
        "--matched-profiles",
        "--port",
        "18765",
        "--token-file",
        "/opt/book/agent-vscode/recall.token"
      ],
      "command": "/opt/Ever Nook/核心/evernook-mcp",
      "type": "stdio"
    }
  }
}
"#
    );
    assert_eq!(
        adapter("zed").render_config(&launch("zed")).unwrap(),
        r#"{
  "context_servers": {
    "evernook": {
      "args": [
        "mcp",
        "--compact",
        "--matched-profiles",
        "--port",
        "18765",
        "--token-file",
        "/opt/book/agent-zed/recall.token"
      ],
      "command": "/opt/Ever Nook/核心/evernook-mcp",
      "env": {}
    }
  }
}
"#
    );
    assert_eq!(
        adapter("openclaw")
            .render_config(&launch("openclaw"))
            .unwrap(),
        r#"{
  "mcp": {
    "servers": {
      "evernook": {
        "args": [
          "mcp",
          "--compact",
          "--matched-profiles",
          "--port",
          "18765",
          "--token-file",
          "/opt/book/agent-openclaw/recall.token"
        ],
        "command": "/opt/Ever Nook/核心/evernook-mcp"
      }
    }
  }
}
"#
    );
}

#[test]
fn registry_enumerates_every_host_once_with_consistent_capabilities() {
    let ids: Vec<_> = adapters::all().iter().map(|a| a.id()).collect();
    assert_eq!(
        ids,
        [
            "codex",
            "claude",
            "opencode",
            "dsh",
            "generic",
            "cursor",
            "windsurf",
            "vscode",
            "cline",
            "roo",
            "claude-desktop",
            "zed",
            "openclaw",
            "gemini-cli",
        ]
    );
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
    assert!(adapters::find("unknown").is_none());
    assert!(adapters::find("Codex").is_none());
    let reserved = [
        "profile.json",
        "capture.json",
        "recall.token",
        "capture.token",
        "outbox.sqlite3",
    ];
    let catalog = adapters::catalog();
    assert_eq!(catalog.as_array().unwrap().len(), ids.len());
    for (a, row) in adapters::all().iter().zip(catalog.as_array().unwrap()) {
        let id = a.id();
        // The id doubles as the default entry name.
        assert!(
            id.len() <= 48
                && id.as_bytes()[0].is_ascii_lowercase()
                && id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
            "{id}"
        );
        assert_eq!(row["id"], id);
        assert_eq!(row["file"], a.config_file());
        assert!(!a.display_name().is_empty() && !a.verify_hint().is_empty());
        assert!(!a.config_target().is_empty());
        assert!(a.docs().iter().all(|u| u.starts_with("https://")), "{id}");
        assert!(!reserved.contains(&a.config_file()), "{id}");
        let hooks = a.supports(CaptureMode::Hooks);
        assert_eq!(a.hook_file().is_some(), hooks, "{id}");
        assert_eq!(a.hook_turn_field().is_some(), hooks, "{id}");
        assert_eq!(a.render_hooks(&hook(id)).unwrap().is_some(), hooks, "{id}");
        assert_ne!(a.hook_file(), Some(a.config_file()), "{id}");
        for (file, _) in a
            .companions(
                Path::new(&std::env::temp_dir().join("evernook")),
                &std::env::temp_dir(),
                1,
            )
            .unwrap()
        {
            assert!(!reserved.contains(&file) && file != a.config_file(), "{id}");
        }
        let body = a.render_config(&launch(id)).unwrap();
        assert!(
            body.contains("--matched-profiles") && !body.contains("capture"),
            "{id}"
        );
        if a.config_file().ends_with(".json") {
            serde_json::from_str::<Value>(&body).unwrap();
        }
    }
    let read_only: Vec<_> = adapters::all()
        .iter()
        .filter(|a| a.capture_modes().is_empty())
        .map(|a| a.id())
        .collect();
    assert_eq!(read_only, &ids[5..]);
}

fn mcp_executable() -> std::path::PathBuf {
    let exe = std::env::current_exe().unwrap();
    let sibling = exe.with_file_name(format!("evernook-mcp{}", std::env::consts::EXE_SUFFIX));
    if sibling.is_file() { sibling } else { exe }
}

#[test]
fn every_host_pairs_read_only_and_capture_needs_a_supported_opt_in() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("合成 账本")).unwrap();
    let sink = ledger.clone();
    let server = serve(&ledger, 0, move |token, op, _| {
        if op != "memory_map" {
            return Err("unexpected_op".into());
        }
        sink.read(|db| authorize(db, token, "recall"))?;
        Ok(serde_json::json!({}))
    })
    .unwrap();
    let port = server.port();
    for a in adapters::all() {
        let id = a.id();
        let first = connect(&ledger, id, None, port, "off").unwrap();
        assert_eq!(first["host"], id);
        assert_eq!(first["capture"], "off");
        assert_eq!(first["files"], serde_json::json!([a.config_file()]));
        let folder = Path::new(first["profile"].as_str().unwrap());
        let token = fs::read_to_string(folder.join("recall.token")).unwrap();
        let reader = ledger.read(|db| authorize(db, &token, "recall")).unwrap();
        assert_eq!(reader.entry, format!("{id}.recall"));
        assert!(!folder.join("capture.token").exists());
        if let Some(file) = a.hook_file() {
            assert!(!folder.join(file).exists(), "{id}");
        }
        let expected = McpLaunch::new(&mcp_executable(), &folder.join("recall.token"), port)
            .and_then(|mcp| a.render_config(&mcp))
            .unwrap();
        let written = fs::read_to_string(folder.join(a.config_file())).unwrap();
        assert_eq!(lf(&written), expected, "{id}");
        assert!(!written.contains(&token));
        assert_eq!(connect(&ledger, id, None, port, "").unwrap(), first);
        let agent = Agent::open(folder).unwrap();
        let status = agent.status().unwrap();
        assert_eq!(status["host"], id);
        assert_eq!(status["recall"], "ok");
        assert_eq!(status["writer"], "off");
        if a.capture_modes().is_empty() {
            for capture in ["normal", "private"] {
                let entry = format!("{}-write", id);
                assert_eq!(
                    connect(&ledger, id, Some(&entry), port, capture)
                        .unwrap_err()
                        .0,
                    "capture_not_supported"
                );
                assert!(!ledger.root.join(format!("agent-{entry}")).exists());
                assert_eq!(
                    connect(&ledger, id, None, port, capture).unwrap_err().0,
                    "capture_not_supported"
                );
            }
            let prompt = serde_json::json!({"hook_event_name":"UserPromptSubmit",
                "session_id":"s","prompt_id":"1","turn_id":"1","prompt":"合成"});
            assert_eq!(agent.hook(&prompt).unwrap_err().0, "unsupported_hook");
            // A capture file planted next to a read-only pairing is rejected.
            fs::write(folder.join("capture.json"), r#"{"privacy":"normal"}"#).unwrap();
            assert!(Agent::open(folder).is_err());
            assert!(connect(&ledger, id, None, port, "").is_err());
            fs::remove_file(folder.join("capture.json")).unwrap();
        }
    }
}

#[test]
fn hook_capture_is_opt_in_and_legacy_claude_hooks_still_reconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("hooks")).unwrap();
    let codex = connect(&ledger, "codex", None, 18765, "normal").unwrap();
    assert_eq!(
        codex["files"],
        serde_json::json!(["config.toml", "hooks.json"])
    );
    let codex_hooks = Path::new(codex["profile"].as_str().unwrap()).join("hooks.json");
    assert!(
        !fs::read_to_string(codex_hooks)
            .unwrap()
            .contains("PreCompact")
    );

    let first = connect(&ledger, "claude", None, 18765, "private").unwrap();
    assert_eq!(
        first["files"],
        serde_json::json!([".mcp.json", "settings.json"])
    );
    let folder = Path::new(first["profile"].as_str().unwrap());
    let settings = folder.join("settings.json");
    let current = fs::read_to_string(&settings).unwrap();
    assert!(current.contains("PreCompact") && current.contains("agent-hook"));
    // A pairing generated before PreCompact keeps working untouched.
    let core = std::env::current_exe().unwrap();
    let legacy = adapter("claude")
        .legacy_hooks(&HookLaunch::new(&core, folder).unwrap())
        .unwrap()
        .remove(0);
    fs::write(&settings, &legacy).unwrap();
    assert_eq!(connect(&ledger, "claude", None, 18765, "").unwrap(), first);
    assert_eq!(fs::read_to_string(&settings).unwrap(), legacy);
    fs::write(
        &settings,
        legacy.replace("\"timeout\": 3", "\"timeout\": 4"),
    )
    .unwrap();
    assert_eq!(
        connect(&ledger, "claude", None, 18765, "").unwrap_err().0,
        "agent_profile_conflict"
    );
}

#[test]
fn integration_bundle_stays_portable_and_in_sync() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../integrations");
    let read = |p: &str| lf(&fs::read_to_string(root.join(p)).unwrap());
    let skill = read("skills/evernook-memory/SKILL.md");
    assert!(skill.starts_with("---\nname: evernook-memory\ndescription: "));
    assert_eq!(
        read("claude-code/evernook/skills/evernook-memory/SKILL.md"),
        skill
    );
    let plugin: Value =
        serde_json::from_str(&read("claude-code/evernook/.claude-plugin/plugin.json")).unwrap();
    assert_eq!(plugin["name"], "evernook");
    let mcp: Value = serde_json::from_str(&read("claude-code/evernook/.mcp.json")).unwrap();
    let server = &mcp["mcpServers"]["evernook"];
    let args: Vec<_> = server["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let expected = launch("x");
    assert_eq!(args.len(), expected.args.len());
    for (arg, want) in args.iter().zip(&expected.args).take(5) {
        if !want.chars().all(|c| c.is_ascii_digit()) {
            assert_eq!(arg, want);
        }
    }
    assert_eq!(args[5], "--token-file");
    let hooks: Value = serde_json::from_str(&read(
        "claude-code/evernook/hooks/capture-hooks.example.json",
    ))
    .unwrap();
    for event in ["UserPromptSubmit", "Stop", "StopFailure", "PreCompact"] {
        assert!(hooks["hooks"][event].is_array(), "{event}");
    }
    // Capture is never active by default and no file pins a machine path.
    assert!(!root.join("claude-code/evernook/hooks/hooks.json").exists());
    for file in [
        "claude-code/evernook/.mcp.json",
        "claude-code/evernook/hooks/capture-hooks.example.json",
        "claude-code/evernook/.claude-plugin/plugin.json",
    ] {
        let text = read(file);
        assert!(
            !text.contains(":\\") && !text.contains("/Users/") && !text.contains("/home/"),
            "{file}"
        );
        assert!(!text.contains("capture.token"), "{file}");
    }
}
