//! Exercise the snippets shipped to hosts without reading any host's home
//! directory or invoking a remote model.
use super::{Process, Result, Sandbox, ensure, mcp::Reader, path_text, same, text};
use serde_json::{Value, json};
use std::path::Path;

const CASES: [(&str, &str, &str); 3] = [
    ("codex", "config.toml", "帆船记录册 JQ-738"),
    ("claude", ".mcp.json", "底片文件夹 CX-842"),
    ("dsh", "dsh.json", "月台寄存柜 GR-217"),
];

impl Sandbox<'_> {
    pub(super) fn check_reader(
        &self,
        reader: &Path,
        config: &Value,
        host: &str,
        port: u16,
    ) -> Result<()> {
        same(reader, &config["command"])?;
        let args = &config["args"];
        ensure(
            args.as_array().is_some_and(|v| v.len() == 7)
                && args[0] == "mcp"
                && args[1] == "--compact"
                && args[2] == "--matched-profiles"
                && args[3] == "--port"
                && text(&args[4])?.parse::<u16>() == Ok(port)
                && args[5] == "--token-file",
            "invalid_mcp_configuration",
        )?;
        same(
            &self.root.join(format!("agent-{host}/recall.token")),
            &args[6],
        )
    }

    fn submit(&self, host: &str, prompt: &str) -> Result<Value> {
        let profile = self.root.join(format!("agent-{host}"));
        let child = Process::start(
            self.home,
            self.core,
            &["agent-submit", path_text(&profile)?],
        )?;
        // The same source IDs in different hosts must not collide.
        child.send(json!({
            "session":"simultaneous", "turn":"one",
            "user":prompt, "assistant":"收到编号"
        }))?;
        child.finish_reply()
    }

    pub(super) fn cross_host(&self, owner: Process, reader: &Path, port: u16) -> Result<()> {
        let mut clients = Vec::new();
        for (host, file, _) in CASES {
            let doc = self.profile(&owner, host, "normal", file)?;
            let config = match host {
                "codex" => &doc["mcp_servers"]["evernook"],
                "claude" => &doc["mcpServers"]["evernook"],
                _ => {
                    let plugin = &doc[0]["insert"][0];
                    ensure(
                        plugin["name"] == "@deepseek-ai/dsh-mcp-client"
                            && plugin["config"]["transport"] == "stdio"
                            && plugin["config"]["serverName"] == "evernook",
                        "invalid_dsh_plugin",
                    )?;
                    &plugin["config"]
                }
            };
            self.check_reader(reader, config, host, port)?;
            clients.push(Reader::start(self.home, reader, config)?);
        }
        let mut receipts = Vec::new();
        for (host, _, prompt) in CASES {
            let first = self.submit(host, prompt)?;
            ensure(
                first["created"] == true
                    && text(&first["ids"]["user"])? != text(&first["ids"]["assistant"])?,
                "host_capture_failed",
            )?;
            receipts.push(first["ids"].clone());
        }
        check_reads(&mut clients)?;
        owner.close(None)?;
        let (owner, _) = self.launch(port)?;
        for ((host, _, prompt), ids) in CASES.into_iter().zip(receipts) {
            let replay = self.submit(host, prompt)?;
            ensure(
                replay["created"] == false && replay["ids"] == ids,
                "duplicate_host_turn",
            )?;
        }
        check_reads(&mut clients)?;
        for client in clients {
            client.close()?;
        }
        owner.close(None)?;
        println!("PASS Codex, Claude Code and dsh configs, cross-host recall and restart replay");
        Ok(())
    }
}

fn check_reads(clients: &mut [Reader]) -> Result<()> {
    for client in clients {
        for (_, _, prompt) in CASES {
            let (subject, code) = prompt.split_once(' ').ok_or("invalid_fixture")?;
            ensure(
                client.recall(subject, true)?.contains(code),
                "missing_host_turn",
            )?;
        }
        ensure(
            client.absent("NK-521", true)?,
            "private_or_hidden_host_turn",
        )?;
    }
    Ok(())
}
