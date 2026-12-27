//! Installed-binary acceptance. Only public pipes, CLI, HTTP and generated
//! host configuration may cross the boundary. Never open the database here.

mod child;
mod http;
mod mcp;

use child::Process;
use evernook_storage::Result;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const PRIVATE: &str = "临时材料";
const QUESTION: &str = "合成样张编号 VP-993";

fn ensure(ok: bool, code: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(code.into()) }
}

fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "missing_string".into())
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| "unsupported_path".into())
}

fn bundle(core: &Path) -> Result<PathBuf> {
    ensure(
        core.is_absolute() && core.is_file(),
        "absolute_core_path_required",
    )?;
    let reader = core.with_file_name(format!("evernook-mcp{}", std::env::consts::EXE_SUFFIX));
    ensure(
        reader.is_file() && reader.canonicalize()? != core.canonicalize()?,
        "missing_mcp_sibling",
    )?;
    Ok(reader)
}

fn same(path: &Path, other: &Value) -> Result<()> {
    let other = Path::new(text(other)?);
    ensure(
        other.is_absolute() && path.canonicalize()? == other.canonicalize()?,
        "unexpected_generated_path",
    )
}

struct Sandbox<'a> {
    home: &'a Path,
    core: &'a Path,
    root: PathBuf,
}

impl Sandbox<'_> {
    fn launch(&self, port: u16) -> Result<(Process, Value)> {
        let child = Process::start(
            self.home,
            self.core,
            &[
                "desktop",
                path_text(&self.root)?,
                "--port",
                &port.to_string(),
            ],
        )?;
        let info = child.receive()?;
        same(&self.root, &info["root"])?;
        ensure(
            child.request(json!({"op":"ping"}))?["ok"] == true,
            "desktop_ping_failed",
        )?;
        ensure(
            child.request(json!({"op":"model_status"}))?["config"]["mode"] == "off"
                && child.request(json!({"op":"capture_status"}))?["running"] == false,
            "unexpected_auto_activation",
        )?;
        Ok((child, info))
    }

    fn profile(&self, desktop: &Process, host: &str, capture: &str, file: &str) -> Result<Value> {
        let profile = desktop.request(json!({"op":"connect","host":host,"capture":capture}))?;
        let dir = self.root.join(format!("agent-{host}"));
        same(&dir, &profile["profile"])?;
        ensure(profile["capture"] == capture, "wrong_capture_scope")?;
        let config = dir.join(file);
        ensure(
            config
                .canonicalize()?
                .starts_with(self.root.canonicalize()?),
            "unexpected_profile",
        )?;
        Ok(serde_json::from_slice(&fs::read(config)?)?)
    }

    fn one(&self, args: &[&str]) -> Result<Value> {
        Process::start(self.home, self.core, args)?.finish_reply()
    }

    fn hook(&self, hooks: &Value, event: &str, id: &str, body: &str, offline: bool) -> Result<()> {
        let hook = &hooks[event][0]["hooks"][0];
        same(self.core, &hook["command"])?;
        let args = &hook["args"];
        ensure(
            args.as_array().is_some_and(|a| a.len() == 2) && args[0] == "agent-hook",
            "invalid_hook_command",
        )?;
        same(&self.root.join("agent-claude"), &args[1])?;
        let process = Process::start(self.home, self.core, &[text(&args[0])?, text(&args[1])?])?;
        let mut payload = json!({"session_id":"local","prompt_id":id,"hook_event_name":event});
        if event == "UserPromptSubmit" {
            payload["prompt"] = json!(body)
        } else {
            payload["last_assistant_message"] = json!(format!("已收到{body}"))
        }
        process.send(payload)?;
        if offline {
            return process.close(Some("turn_queued:service_unavailable"));
        }
        // Hooks parse a single stdin document and wait for EOF before replying.
        let response = process.finish_reply()?;
        ensure(response == json!({}), "unexpected_hook_output")
    }
}

pub fn check_bundle(core: &Path) -> Result<()> {
    let reader = bundle(core)?;
    let temp = tempfile::Builder::new().prefix("en-installed-").tempdir()?;
    let sandbox = Sandbox {
        home: temp.path(),
        core,
        root: temp.path().join("临时 账本"),
    };
    let (desktop, info) = sandbox.launch(0)?;
    let port = info["port"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or("missing_rpc_port")?;
    let viewer = http::Viewer::parse(text(&info["viewer"])?)?;
    let note = json!({"op":"note","text":"纸样编号 NK-521","id":"once","privacy":"normal"});
    let public = desktop.request(note.clone())?;
    let private_note = json!({"op":"note","text":format!("私密纸样 NK-521 {PRIVATE}"),"id":"secret","privacy":"private"});
    let secret = desktop.request(private_note)?;
    ensure(
        public["created"] == true && secret["created"] == true && public["id"] != secret["id"],
        "note_creation_failed",
    )?;
    desktop.send(json!({"op":"inspect","id":secret["id"]}))?;
    ensure(
        desktop.receive()? == json!({"error":"item_unavailable"}),
        "private_note_inspectable",
    )?;
    viewer.check()?;
    println!("PASS desktop, viewer and isolated notes");

    let generated = sandbox.profile(&desktop, "generic", "off", "mcp.json")?;
    let config = &generated["mcpServers"]["evernook"];
    same(&reader, &config["command"])?;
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
    same(&sandbox.root.join("agent-generic/recall.token"), &args[6])?;
    let writer = sandbox.profile(&desktop, "claude", "normal", "settings.json")?;
    let hooks = &writer["hooks"];
    sandbox.hook(hooks, "UserPromptSubmit", "one", QUESTION, false)?;
    sandbox.hook(hooks, "Stop", "one", QUESTION, false)?;
    let (current, source) = http::consolidate(&desktop)?;
    println!("PASS generated hooks, quoted model proposal and approval");

    let mut mcp = mcp::Reader::start(temp.path(), &reader, config)?;
    for key in ["VP-993", "NK-521"] {
        ensure(mcp.recall(key, false)?.contains(key), "missing_mcp_recall")?;
    }
    let hidden = sandbox.one(&["hide", path_text(&sandbox.root)?, text(&public["id"])?])?;
    ensure(
        hidden["id"] == public["id"]
            && hidden["status"] == "hide"
            && mcp.absent("NK-521", false)?,
        "hidden_note_visible",
    )?;
    mcp.verify(&desktop, current, &source)?;
    println!("PASS MCP, history, correction, privacy and withdrawal");

    // Lose the owner process between the prompt and the final reply. A new
    // process must recover the complete turn without user-driven flushing.
    desktop.close(None)?;
    viewer.closed(port)?;
    let (desktop, second) = sandbox.launch(port)?;
    let viewer = http::Viewer::parse(text(&second["viewer"])?)?;
    let deferred = "重启补写 FW-203";
    sandbox.hook(hooks, "UserPromptSubmit", "two", deferred, false)?;
    desktop.interrupt()?;
    viewer.closed(port)?;
    sandbox.hook(hooks, "Stop", "two", deferred, true)?;
    let profile = sandbox.root.join("agent-claude");
    let queue = sandbox.one(&["agent-status", path_text(&profile)?])?;
    ensure(
        queue["pending"] == 0 && queue["ready"] == 1,
        "missing_offline_turn",
    )?;
    let (next, ready) = sandbox.launch(port)?;
    let changed = http::Viewer::parse(text(&ready["viewer"])?)?;
    ensure(
        ready["port"] == port
            && ready["viewer"] != info["viewer"]
            && ready["viewer"] != second["viewer"],
        "invalid_restart",
    )?;
    let after = sandbox.one(&["agent-status", path_text(&profile)?])?;
    ensure(
        after["ready"] == 0 && after["writer"] == "ok" && after["recall"] == "ok",
        "outbox_not_recovered",
    )?;
    let repeated = next.request(note)?;
    ensure(
        repeated["created"] == false && repeated["id"] == public["id"],
        "note_replay_changed",
    )?;
    // The desktop evidence list is user-only. Inspect the paired reply
    // separately and compare both receipt IDs after re-delivery.
    let recovered = || -> Result<Value> {
        let page = next.request(json!({"op":"review","state":"evidence","search":"FW-203"}))?;
        let user = &page["items"][0];
        ensure(
            page["total"] == 1 && user["text"] == deferred && user["role"] == "user",
            "wrong_recovery_count",
        )?;
        let detail = next.request(json!({"op":"inspect","id":user["id"]}))?;
        let reply = &detail["partner"];
        ensure(
            reply["role"] == "assistant" && text(&reply["text"])? == format!("已收到{deferred}"),
            "missing_recovered_reply",
        )?;
        Ok(json!([text(&user["id"])?, text(&reply["id"])?]))
    };
    let first = recovered()?;
    sandbox.hook(hooks, "UserPromptSubmit", "two", deferred, false)?;
    sandbox.hook(hooks, "Stop", "two", deferred, false)?;
    ensure(
        recovered()? == first && mcp.recall("FW-203", true)?.contains(deferred),
        "duplicate_or_lost_turn",
    )?;
    for hidden in ["NK-521", "VP-993"] {
        ensure(mcp.absent(hidden, true)?, "hidden_after_restart")?;
    }
    mcp.close()?;
    next.close(None)?;
    changed.closed(port)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_explicit_and_the_reader_cannot_fall_back_to_the_core() {
        assert!(bundle(Path::new("evernook")).is_err());
        let temp = tempfile::tempdir().unwrap();
        let core = temp
            .path()
            .join(format!("EverNookCore{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&core, []).unwrap();
        assert!(bundle(&core).is_err());
        let reader = core.with_file_name(format!("evernook-mcp{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&reader, []).unwrap();
        assert_eq!(bundle(&core).unwrap(), reader);
    }

    #[test]
    fn viewer_rejects_non_loopback_schemes_and_header_injection() {
        for address in [
            "http://localhost:1234/#x",
            "https://127.0.0.1:45/#x",
            "http://example.invalid:80/#x",
            "http://127.0.0.1:1234/#\r\nextra",
            "http://127.0.0.1:0/#x",
        ] {
            assert!(http::Viewer::parse(address).is_err());
        }
        assert!(
            http::Viewer::parse(&format!("http://127.0.0.1:55999/#{}", "A".repeat(43))).is_ok()
        );
    }
}
