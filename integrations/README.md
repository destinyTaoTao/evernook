# Integrations

Portable pieces for plugging EverNook into an agent host. They hold no machine
paths, tokens or personal data; every value that differs per machine is an
environment variable or placeholder.

| Path | What it is |
| --- | --- |
| `skills/evernook-memory/SKILL.md` | Portable [Agent Skill](https://agentskills.io/) with EverNook retrieval discipline: orient → recall → read_topic/read_fact, explicit history, untrusted-data handling, abstention, no tokens. Copy it into any host that loads `SKILL.md` skills |
| `claude-code/evernook/` | Claude Code plugin skeleton: `.claude-plugin/plugin.json`, a read-only `.mcp.json`, the same skill, and an opt-in capture hook template |

## Preferred path: `connect`

`evernook connect <ledger> <host>` writes exact, owner-only snippets into the
pairing folder for every registered host (`codex`, `claude`, `opencode`,
`dsh`, `generic`, `cursor`, `windsurf`, `vscode`, `cline`, `roo`,
`claude-desktop`, `zed`, `openclaw`, `gemini-cli`). Merge the listed file into
the host yourself; EverNook never edits host settings. New hosts are
read-only; `--capture` is accepted only for hosts that declare a capture mode
(see `crates/host/src/adapters/`). Details: [docs/hosts.md](../docs/hosts.md).

## Claude Code plugin

1. Pair a read-only entry: `evernook connect <ledger> claude --port <port>`.
2. Export, in the environment that starts Claude Code:
   - `EVERNOOK_MCP_BIN` - absolute path of `evernook-mcp` (or the core
     executable; the first argument stays `mcp`)
   - `EVERNOOK_RECALL_TOKEN_FILE` - absolute path of the pairing's
     `recall.token` (the file path, never its contents)
   - `EVERNOOK_PORT` - service port, default `18765`
3. Load the plugin, e.g. `claude --plugin-dir integrations/claude-code/evernook`,
   then check `/mcp` lists `evernook` and call `memory_map` once.

Capture stays off. To opt in, pair with `--capture normal|private`, set
`EVERNOOK_BIN` (core executable) and `EVERNOOK_CAPTURE_PROFILE` (pairing
folder), review `hooks/capture-hooks.example.json` and copy it to
`hooks/hooks.json` in your local copy. `PreCompact` retries completed turns
queued during an outage before compaction and never blocks it.

Do not commit a filled-in copy of these files or a pairing folder.
