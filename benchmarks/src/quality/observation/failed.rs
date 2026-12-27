//! Only used when the strict observer already rejected the run. Never changes
//! the failure into a pass. Preserve completed public calls for offline replay.
use super::{guards, lines, permitted, record};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(in crate::quality) fn diagnostics(meta: &Value, out: &[u8], err: &[u8]) -> Vec<Value> {
    let mode = meta["access"].as_str().unwrap_or("");
    let mut events = Vec::new();
    let mut calls = HashMap::<String, Value>::new();
    let mut session = meta["session"].as_str().map(str::to_owned);
    for raw in lines(out).filter(|s| s.starts_with(b"{")) {
        let Ok(row) = record(raw) else { continue };
        let id = row["callId"].as_str().unwrap_or("");
        match row["type"].as_str().unwrap_or("") {
            "tool_call" => {
                if !id.is_empty()
                    && !id.starts_with("evernook-history-")
                    && row.get("origin").is_none()
                    && row["input"].is_object()
                    && row["tool"].as_str().is_some_and(|s| permitted(mode, s))
                {
                    calls.insert(id.to_owned(),json!({"type":"tool_call","callId":id,"tool":row["tool"],"input":row["input"]}));
                } else {
                    calls.remove(id);
                    events.push(json!({"type":"unexpected_tool"}));
                }
            }
            "tool_result" => {
                if let Some(call) = calls.remove(id)
                    && row["status"] == "completed"
                    && row["error"].is_null()
                    && row.get("error_code").is_none()
                    && row.get("origin").is_none()
                    && (row["result"].is_string() || row["result"].is_object())
                {
                    events.push(call);
                    events.push(json!({"type":"tool_result","callId":id,"status":"completed","result":row["result"]}));
                } else {
                    events.push(json!({"type":"tool_failure"}));
                }
            }
            "status" if row["phase"] == "step_end" => {
                if !calls.is_empty() {
                    events.push(json!({"type":"tool_failure"}));
                    calls.clear();
                }
                let mut usage = json!({});
                for key in ["inputTokens", "outputTokens"] {
                    if let Some(count) = row["usage"][key].as_u64() {
                        usage[key] = json!(count);
                    }
                }
                events.push(json!({"type":"step_end","usage":usage}));
            }
            "final" if row["text"].is_string() && row["sessionId"].is_string() => {
                session = row["sessionId"].as_str().map(str::to_owned);
                events.push(json!({"type":"final","sessionId":row["sessionId"],"reason":{"kind":row["reason"]["kind"].as_str()},"text":row["text"]}));
            }
            _ => (),
        }
    }
    if !calls.is_empty() {
        events.push(json!({"type":"tool_failure"}));
    }
    let mut observations = session
        .and_then(|id| guards(err, mode, &id).ok())
        .unwrap_or_default();
    observations.extend(events);
    for row in &mut observations {
        for key in ["case", "attempt", "phase"] {
            row[key] = meta[key].clone();
        }
        row["failed_turn"] = json!(true);
    }
    observations
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_bad_call_does_not_erase_successes_or_improve_the_answer_score() {
        let meta = json!({"case":"synthetic","phase":"followup","access":"targeted","attempt":1});
        let data=[
            json!({"type":"tool_call","callId":"A","tool":super::super::RECALL,"input":{"query":"sample"}}),
            json!({"type":"tool_result","callId":"A","result":"stale","status":"completed"}),
            json!({"type":"tool_call","callId":"B","tool":"unknown","input":{"private":"NEVER_LOG"}}),
            json!({"type":"tool_result","callId":"B","result":"NEVER_LOG","status":"completed"}),
            json!({"type":"final","reason":{"kind":"completed"},"sessionId":"isolated","text":"actual","raw":"NEVER_LOG"}),
        ].map(|e|e.to_string()).join("\n");
        let events = diagnostics(&meta, data.as_bytes(), b"NEVER_LOG");
        assert!(events.iter().all(|e| e["failed_turn"] == true));
        assert_eq!(events[1]["result"], "stale");
        assert_eq!(events.last().unwrap()["text"], "actual");
        assert!(!json!(events).to_string().contains("NEVER_LOG"));
    }
}
