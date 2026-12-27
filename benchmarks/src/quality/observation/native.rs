//! Pair each headless tool event by step and call ID. A later completed
//! answer cannot make an unmatched or failed tool call successful.
use super::{INVALID, NOT_ALLOWED, RECALL, lines, permitted, record};
use evernook_storage::Result;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const FAILED: &str = "incomplete_tool_receipt";
pub(super) type Position = (u64, u64);
#[derive(Default)]
pub(super) struct Stream {
    pub events: Vec<Value>,
    pub boundaries: Vec<(usize, Position)>,
    pub attempts: HashMap<Position, (u64, u64)>,
}

pub(super) fn position(row: &Value) -> Option<Position> {
    let turn = row["turn"].as_u64().filter(|n| *n > 0)?;
    let step = row["step"].as_u64().filter(|n| *n > 0)?;
    Some((turn, step))
}

pub(super) fn project(stdout: &[u8], access: &str) -> Result<Stream> {
    let history = access == "history";
    let mut stream = Stream::default();
    let mut called = HashSet::new();
    let mut completed = HashSet::new();
    let (mut step, mut active) = (None, None);
    let mut finished = false;
    for line in lines(stdout).filter(|line| line.starts_with(b"{")) {
        let input = record(line)?;
        let kind = input["type"].as_str().unwrap_or("");
        let event = match kind {
            "tool_call" | "tool_result" => {
                let id = input["callId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(FAILED)?;
                let key = (step, id.to_owned());
                if history && (input.get("origin").is_some() || id.starts_with("evernook-history-"))
                {
                    return Err(NOT_ALLOWED.into());
                }
                if kind == "tool_call" {
                    let tool = input["tool"]
                        .as_str()
                        .filter(|s| permitted(access, s))
                        .ok_or(NOT_ALLOWED)?;
                    if !called.insert(key) || !input["input"].is_object() {
                        return Err(FAILED.into());
                    }
                    if history {
                        let counts = stream
                            .attempts
                            .entry(active.ok_or("invalid_history_step")?)
                            .or_default();
                        counts.0 += 1;
                        counts.1 += u64::from(tool == RECALL);
                    }
                    json!({"type":kind,"callId":id,"tool":tool,"input":input["input"]})
                } else {
                    if !called.contains(&key)
                        || !completed.insert(key)
                        || input["status"] != "completed"
                        || input.get("result").is_none()
                        || !input["error"].is_null()
                        || input.get("error_code").is_some()
                    {
                        return Err(FAILED.into());
                    }
                    json!({"type":kind,"callId":id,"status":"completed","result":input["result"]})
                }
            }
            "status" if input["phase"] == "step_start" => {
                if history && active.is_some() {
                    return Err("invalid_history_step".into());
                }
                step = input["step"].as_u64().filter(|n| *n > 0);
                active = position(&input);
                continue;
            }
            "status" if input["phase"] == "step_end" => {
                if input.get("usage").is_some_and(|u| !u.is_object()) {
                    return Err(INVALID.into());
                }
                let mut usage = json!({});
                for key in ["inputTokens", "outputTokens"] {
                    if let Some(value) = input["usage"].get(key) {
                        usage[key] = json!(value.as_u64().ok_or(INVALID)?);
                    }
                }
                if history {
                    let point = active
                        .filter(|p| Some(*p) == position(&input))
                        .ok_or("invalid_history_step")?;
                    stream.boundaries.push((stream.events.len(), point));
                }
                step = None;
                active = None;
                json!({"type":"step_end","usage":usage})
            }
            "final" => json!({"type":kind,"sessionId":input["sessionId"],
                "reason":{"kind":input["reason"]["kind"]},"text":input["text"]}),
            _ => continue,
        };
        if finished {
            return Err(INVALID.into());
        }
        finished = kind == "final";
        stream.events.push(event);
    }
    if called != completed {
        return Err(FAILED.into());
    }
    if history && active.is_some() {
        return Err("invalid_history_step".into());
    }
    Ok(stream)
}
