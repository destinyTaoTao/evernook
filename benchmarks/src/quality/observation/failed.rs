//! Only used when the strict observer already rejected the run. Never changes
//! the failure into a pass. Preserve completed public calls for offline replay.
use super::{guards, lines, permitted, record};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(in crate::quality) fn diagnostics(meta: &Value, out: &[u8], err: &[u8]) -> Vec<Value> {
    let mode = meta["access"].as_str().unwrap_or("");
    let mut events = Vec::new();
    let mut calls = HashMap::<String, Value>::new();
    let mut step = 1;
    let mut proposed = 0;
    let mut completed = 0;
    let mut session = meta["session"].as_str().map(str::to_owned);
    for raw in lines(out).filter(|s| s.starts_with(b"{")) {
        let Ok(row) = record(raw) else { continue };
        let id = row["callId"].as_str().unwrap_or("");
        match row["type"].as_str().unwrap_or("") {
            "tool_call" => {
                proposed += 1;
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
                let call = calls.remove(id);
                if let Some(call) = &call
                    && row["status"] == "completed"
                    && row["error"].is_null()
                    && row.get("error_code").is_none()
                    && row.get("origin").is_none()
                    && (row["result"].is_string() || row["result"].is_object())
                {
                    completed += 1;
                    events.push(call.clone());
                    events.push(json!({"type":"tool_result","callId":id,"status":"completed","result":row["result"]}));
                } else {
                    // No argument, payload, process output or arbitrary error
                    // strings may escape from a failed tool. Report just the
                    // execution order and the narrow class of failure.
                    let reason = if call.is_none() {
                        "unmatched_result"
                    } else if row["error_code"] == "EVERNOOK_TRIAL_TOOLS" {
                        "policy_denied"
                    } else if row["status"] != "completed" {
                        "not_completed"
                    } else {
                        "invalid_result"
                    };
                    events.push(json!({"type":"tool_failure","reason":reason,
                        "step":step,"proposed":proposed,"completed_before":completed}));
                }
            }
            "status" if row["phase"] == "step_end" => {
                if !calls.is_empty() {
                    events.push(json!({"type":"tool_failure","reason":"missing_result",
                        "step":step,"proposed":proposed,"completed_before":completed}));
                    calls.clear();
                }
                let mut usage = json!({});
                for key in ["inputTokens", "outputTokens"] {
                    if let Some(count) = row["usage"][key].as_u64() {
                        usage[key] = json!(count);
                    }
                }
                events.push(json!({"type":"step_end","usage":usage}));
                step += 1;
                proposed = 0;
                completed = 0;
            }
            "final" if row["text"].is_string() && row["sessionId"].is_string() => {
                session = row["sessionId"].as_str().map(str::to_owned);
                events.push(json!({"type":"final","sessionId":row["sessionId"],"reason":{"kind":row["reason"]["kind"].as_str()},"text":row["text"]}));
            }
            _ => (),
        }
    }
    if !calls.is_empty() {
        events.push(json!({"type":"tool_failure","reason":"end_of_stream",
            "step":step,"proposed":proposed,"completed_before":completed}));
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
    fn a_second_closed_call_is_a_failure_without_logging_its_contents() {
        let meta = json!({"case":"synthetic","phase":"followup","access":"current","attempt":1});
        let recall = super::super::RECALL;
        let data = [
            json!({"type":"status","phase":"step_end"}),
            json!({"type":"tool_call","callId":"A","tool":recall,"input":{"query":"fixture"}}),
            json!({"type":"tool_result","callId":"A","result":"{}","status":"completed"}),
            json!({"type":"tool_call","callId":"B","tool":recall,"input":{"query":"SECRET"}}),
            json!({"type":"tool_result","callId":"B","result":"SECRET","status":"rejected",
                "error":"SECRET","error_code":"EVERNOOK_TRIAL_TOOLS"}),
            json!({"type":"tool_call","callId":"C","tool":recall,"input":{"query":"SECRET"}}),
            json!({"type":"status","phase":"step_end"}),
        ]
        .map(|e| e.to_string())
        .join("\n");
        let rows = diagnostics(&meta, data.as_bytes(), b"");
        let failures: Vec<_> = rows
            .iter()
            .filter(|r| r["type"] == "tool_failure")
            .collect();
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[0]["reason"], "policy_denied");
        assert_eq!(failures[0]["step"], 2);
        assert_eq!(failures[0]["proposed"], 2);
        assert_eq!(failures[0]["completed_before"], 1);
        assert_eq!(failures[1]["reason"], "missing_result");
        assert!(rows.iter().all(|r| r["failed_turn"] == true));
        assert!(!json!(rows).to_string().contains("SECRET"));
    }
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
