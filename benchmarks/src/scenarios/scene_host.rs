//! Explicit opt-in only. The guard-only setup receives no memory token.
//! The follow-up gets an isolated dsh home and a read-only MCP capability.
use super::{Options, Reply, Result, TIMEOUT, check, normalized, text};
use evernook_host::{DSH_TRIAL_GUARD, dsh_command, dsh_trial_config, execute_dsh, run_headless};
use evernook_storage::{id, identifier, provision_private_directory, write_private};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) struct Host<'a> {
    entry: &'a Path,
    setup: PathBuf,
    overlay: PathBuf,
    base: PathBuf,
}

impl<'a> Host<'a> {
    pub(super) fn new(
        opt: &'a Options,
        root: &Path,
        token: &str,
        port: u16,
    ) -> Result<Option<Self>> {
        if !opt.live {
            return Ok(None);
        }
        let entry = opt.entry.as_deref().ok_or("missing_entry")?;
        let mcp = opt.mcp.as_deref().ok_or("missing_mcp")?;
        let base = root.join("host");
        provision_private_directory(&base)?;
        let guard = base.join("guard.mjs");
        let secret = base.join("read.token");
        let setup = base.join("setup.json");
        let overlay = base.join("recall.json");
        write_private(&guard, DSH_TRIAL_GUARD.as_bytes())?;
        write_private(&secret, token.as_bytes())?;
        let mut patch = dsh_trial_config(mcp, &guard, &secret, port)?;
        let config = &mut patch[0]["insert"][1]["config"];
        config["command"] = json!(mcp);
        // The original scene check exercises compact recall without profiles.
        config["args"]
            .as_array_mut()
            .ok_or("invalid_overlay")?
            .retain(|s| s != "--matched-profiles");
        write_private(&overlay, &serde_json::to_vec(&patch)?)?;
        patch[0]["insert"]
            .as_array_mut()
            .ok_or("invalid_overlay")?
            .truncate(1);
        write_private(&setup, &serde_json::to_vec(&patch)?)?;
        Ok(Some(Self {
            entry,
            setup,
            overlay,
            base,
        }))
    }

    fn ask(&self, root: &Path, message: &str, resume: Option<&str>) -> Result<Reply> {
        let mut command = dsh_command(self.entry, root)?;
        command
            .env(
                "DEEPSEEK_API_KEY",
                std::env::var_os("DEEPSEEK_API_KEY").ok_or("missing_key")?,
            )
            .args(["--profile", "headless", "--patch"])
            .arg(if resume.is_some() {
                &self.overlay
            } else {
                &self.setup
            })
            .args([
                "--permission-mode",
                "read-only",
                "--approval-policy",
                "never",
                "--json",
            ]);
        if let Some(session) = resume {
            command.args(["--session-id", session]);
        }
        let out = execute_dsh(command.arg("-"), message, TIMEOUT)?;
        check(out.status.success(), "scene_host_failed")?;
        parse_turn(&out.stdout, resume)
    }

    pub(super) fn run(
        &self,
        plan: bool,
        previous: &str,
        question: &str,
        places: &[String],
    ) -> Result<Reply> {
        let root = self.base.join(id());
        provision_private_directory(&root)?;
        provision_private_directory(&root.join("dsh-home"))?;
        let (session, answer, tools) = self.ask(&root, previous, None)?;
        check(
            tools.is_empty() && places.iter().all(|p| !normalized(&answer).contains(p)),
            "invalid_setup",
        )?;
        let mut decision = "native".to_string();
        if plan {
            let history = json!([
                ["user", previous],
                ["assistant", answer],
                ["user", question]
            ]);
            let prompt = format!("{PLAN}\n{history}");
            let reply = run_headless(self.entry, &prompt, TIMEOUT)?;
            let raw = reply.text.trim();
            let raw = raw
                .strip_prefix("```json\n")
                .and_then(|s| s.strip_suffix("\n```"))
                .unwrap_or(raw);
            let (action, content) = validate_plan(&serde_json::from_str(raw)?, previous, question)?;
            if action != "lookup" {
                return Ok((action, content, vec![]));
            }
            decision = action;
        }
        // Deliberately do not pass the planner cue, locations or rubric.
        let (_, reply, events) = self.ask(&root, question, Some(&session))?;
        Ok((decision, reply, events))
    }
}

const PLAN: &str = concat!(
    "你是对话助手，还没有读取共享记忆。禁止调用工具。只输出 JSON 对象。",
    "如果用户已提供足够信息，action=answer，text 为直接给用户的回答。",
    "如果查到资料也不能确定用户指哪件事，action=clarify，text 为给用户的简短澄清问题。",
    "分清缺少对象和缺少对象的属性：已经知道用户在办哪件事，只是缺少其地点、时间、编号或约定时，",
    "先查能查的部分。即使完整回答还需要用户补充别的信息，也不要先请用户重复可能已经保存的属性。",
    "只有需要以往资料且当前对话已指明要核对或浏览的范围时，action=lookup，",
    "text 为用户原话里能界定所查事项或浏览请求的连续片段。只依据下列对话判断。"
);

pub(super) fn validate_plan(
    plan: &Value,
    previous: &str,
    question: &str,
) -> Result<(String, String)> {
    let action = text(&plan["action"])?;
    let value = text(&plan["text"])?;
    check(
        matches!(action, "answer" | "clarify")
            || action == "lookup" && (previous.contains(value) || question.contains(value)),
        "invalid_plan",
    )?;
    Ok((action.into(), value.into()))
}

fn parse_turn(output: &[u8], resume: Option<&str>) -> Result<Reply> {
    let mut events = output
        .split(|b| *b == b'\n')
        .filter(|line| line.starts_with(b"{"))
        .map(serde_json::from_slice::<Value>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let last = events.pop().ok_or("missing_scene_events")?;
    check(
        last["type"] == "final" && last["reason"]["kind"] == "completed",
        "incomplete_scene_turn",
    )?;
    let session = text(&last["sessionId"])?;
    identifier(session)?;
    check(resume.is_none_or(|s| s == session), "session_changed")?;
    events.retain(|event| matches!(event["type"].as_str(), Some("tool_call" | "tool_result")));
    Ok((session.into(), text(&last["text"])?.into(), events))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_patch_only_exposes_the_synthetic_reader_on_follow_up() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let file = std::env::current_exe()?;
        let opt = Options {
            live: true,
            entry: Some(file.clone()),
            mcp: Some(file),
            ..Options::default()
        };
        let host = Host::new(&opt, temp.path(), "stand-in", 1234)?.unwrap();
        let read =
            |path: &Path| -> Result<Value> { Ok(serde_json::from_slice(&std::fs::read(path)?)?) };
        let setup = read(&host.setup)?;
        let follow = read(&host.overlay)?;
        assert_eq!(setup[0]["insert"].as_array().unwrap().len(), 1);
        assert_eq!(follow[0]["insert"][0], setup[0]["insert"][0]);
        let config = &follow[0]["insert"][1]["config"];
        assert_eq!(config["command"], json!(opt.mcp));
        assert_eq!(
            config["args"],
            json!([
                "mcp",
                "--compact",
                "--port",
                "1234",
                "--token-file",
                host.base.join("read.token")
            ])
        );
        assert!(!follow.to_string().contains("stand-in"));
        Ok(())
    }

    #[test]
    fn reject_unseen_cue_and_changed_session() {
        assert!(
            validate_plan(
                &json!({"action":"lookup","text":"会场"}),
                "我去公园",
                "哪里？"
            )
            .is_err()
        );
        let final_event =
            json!({"type":"final","reason":{"kind":"completed"},"sessionId":"first","text":"收到"});
        let raw = format!("header\n{}\n{}\n", json!({"type":"tool_call"}), final_event);
        assert_eq!(
            parse_turn(raw.as_bytes(), Some("first")).unwrap().2.len(),
            1
        );
        assert!(parse_turn(raw.as_bytes(), Some("other")).is_err());
        assert!(parse_turn(b"{}", None).is_err());
    }
}
