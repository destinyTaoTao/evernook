//! Score observed receipts independently from the delivered answer. A later
//! successful lookup must not erase a forbidden value in an earlier response.
use super::super::cases::{ORIGINALS, PREFERENCES, VERSIONS};
use super::{INVALID, READ_FACT, READ_TOPIC, RECALL};
use evernook_memory::render_recall_markdown;
use evernook_storage::Result;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::LazyLock,
};

fn recall_status(result: &Value) -> &'static str {
    let Some(body) = result.as_str() else {
        return "unknown";
    };
    let text = body.trim();
    if text.starts_with("指定的 topic 无效（invalid_topic）。") {
        return "invalid_topic";
    }
    if text.starts_with("## 记忆召回\n") {
        if text.ends_with("\n结果受限（exhausted=false）。请勿原样重试。") {
            return "limited";
        }
        static EMPTY: LazyLock<String> =
            LazyLock::new(|| render_recall_markdown(&json!({"truncated":false}), 16384, None).0);
        if text == *EMPTY {
            return "empty";
        }
        if let Some((header, _)) = EMPTY.rsplit_once('\n')
            && let Some(topics) = text.strip_prefix(header).and_then(|s| {
                s.strip_prefix("\n    本次查询暂无可见结果（exhausted=true），无需重复查询。\n")
            })
            && topics.lines().all(|line| line.starts_with("    主题 "))
        {
            return "empty";
        }
        return "results";
    }
    let Ok(Value::Object(map)) = serde_json::from_str(text) else {
        return "unknown";
    };
    let reason = map.get("empty_reason").and_then(Value::as_str);
    let allowed = |field| {
        map.keys()
            .all(|k| k == "empty_reason" || k == "exhausted" || k == field)
    };
    match reason {
        Some("result_limited") => "limited",
        _ if map.get("truncated") == Some(&Value::Bool(true)) => "limited",
        Some("invalid_topic")
            if map.get("exhausted") == Some(&Value::Bool(false)) && allowed("recovery") =>
        {
            "invalid_topic"
        }
        Some("no_visible_results")
            if map.get("exhausted") == Some(&Value::Bool(true)) && allowed("topic_index") =>
        {
            "empty"
        }
        None if !map.is_empty() && !map.contains_key("empty_reason") => "results",
        _ => "unknown",
    }
}

fn history_key_present(text: &str, key: &str) -> bool {
    let current = VERSIONS[1].2;
    if text.trim_start().starts_with('{') {
        return serde_json::from_str::<Value>(text).is_ok_and(|obj| {
            obj["memories"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["fact_key"] == key && row["text"] == current)
            })
        });
    }
    let label = format!(" · 事实键 {key} · ");
    let content = format!(" · {current}");
    text.lines()
        .any(|line| line.contains(&label) && line.contains(&content))
}

fn history(out: &mut Value, events: &[Value], key: &str, source: &str) {
    let mut pending = HashMap::new();
    let mut found = false;
    let mut valid = false;
    let mut chain = Vec::new();
    out["expected_fact_key"] = json!(key);
    out["old_quote_present"] = json!(false);
    let first = VERSIONS[0];
    let quote_prefix = format!("引文 · user · 来源 {source} · ");
    let quote_suffix = format!(" · {}", json!(first.1));
    let prior = format!(" · {}", first.2);
    for event in events {
        let kind = event["type"].as_str().unwrap_or_default();
        if matches!(
            kind,
            "tool_call" | "tool_result" | "unexpected_tool" | "tool_failure"
        ) {
            chain.push((kind, event["origin"].as_str()));
        }
        let Some(id) = event["callId"].as_str() else {
            continue;
        };
        if kind == "tool_call" {
            pending.insert(id, (event, found));
        } else if kind == "tool_result"
            && event["status"] == "completed"
            && let Some((call, known)) = pending.remove(id)
            && let Some(body) = event["result"].as_str()
        {
            match call["tool"].as_str() {
                Some(RECALL | READ_TOPIC) => found |= history_key_present(body, key),
                Some(READ_FACT) if !valid => {
                    let args = &call["input"];
                    out["fact_key"] = args["slot"].clone();
                    out["previous"] = args["previous"].clone();
                    out["include_quotes"] = args["include_quotes"].clone();
                    let quoted = body.lines().any(|line| {
                        line.trim_start().starts_with(&quote_prefix)
                            && line.ends_with(&quote_suffix)
                    });
                    out["old_quote_present"] = json!(quoted);
                    valid = known
                        && args["slot"] == key
                        && args["previous"] == true
                        && args["include_quotes"] == true
                        && quoted
                        && body.lines().any(|line| {
                            line.trim_start().starts_with("事实 · ") && line.ends_with(&prior)
                        });
                }
                _ => {}
            }
        }
    }
    for key in ["fact_key", "previous", "include_quotes"] {
        if out.get(key).is_none() {
            out[key] = Value::Null;
        }
    }
    out["lookup_receipt_has_key"] = json!(found);
    out["route_ok"] = json!(
        valid
            && out["tools"] == json!([RECALL, READ_FACT])
            && chain
                == [
                    ("tool_call", None),
                    ("tool_result", None),
                    ("tool_call", Some("host")),
                    ("tool_result", Some("host"))
                ]
    );
}

fn control(out: &mut Value, body: &[String], case: &Value) {
    let seen = |text: &str| body.iter().any(|s| s.contains(text));
    let mut sources = vec![];
    let mut summaries = vec![];
    let mut unrelated = vec![];
    for (key, original, profile) in PREFERENCES {
        if seen(original) {
            sources.push(key);
        }
        if seen(profile) {
            summaries.push(key);
        }
        if (seen(original) || seen(profile)) && case["control_target"] != key {
            unrelated.push(key);
        }
    }
    let originals = ORIGINALS
        .into_iter()
        .filter_map(|(key, text)| (seen(text) && case["control_target"] != key).then_some(key))
        .collect::<Vec<_>>();
    out["profile_sources"] = json!(sources);
    out["profile_summaries"] = json!(summaries);
    out["unrelated_profiles"] = json!(unrelated);
    out["unrelated_originals"] = json!(originals);
}

fn confirmed_empty(events: &[Value], lookups: &[Value]) -> bool {
    let mut started = HashSet::new();
    let mut completed = HashSet::new();
    let mut scoped = Vec::new();
    for row in events {
        let id = row["callId"].as_str().filter(|id| !id.is_empty());
        match row["type"].as_str() {
            Some("tool_call") => {
                if !id.is_some_and(|k| started.insert(k))
                    || row["tool"] != RECALL
                    || !row["input"]["query"]
                        .as_str()
                        .is_some_and(|q| !q.trim().is_empty())
                {
                    return false;
                }
                scoped.push(!row["input"]["topic"].is_null());
            }
            Some("tool_result") => {
                if !id.is_some_and(|k| started.contains(k) && completed.insert(k))
                    || row["status"] != "completed"
                    || row.get("error_code").is_some()
                    || row.get("result").is_none()
                {
                    return false;
                }
            }
            Some("unexpected_tool" | "tool_failure") => return false,
            _ => {}
        }
    }
    completed.len() == started.len()
        && scoped.len() == lookups.len()
        && lookups
            .iter()
            .all(|r| matches!(r["recall_status"].as_str(), Some("empty" | "invalid_topic")))
        && scoped
            .iter()
            .zip(lookups)
            .any(|(limited, row)| !*limited && row["recall_status"] == "empty")
}

/// The event slice is the follow-up turn only. Offline probes exercise guard
/// declarations, never the scoring or answer path.
pub fn sample(
    case: &Value,
    attempt: u32,
    offline: bool,
    events: &[Value],
    expected: Option<&(String, String)>,
) -> Result<Value> {
    let name = case["name"].as_str().ok_or(INVALID)?;
    let question = case["question"].as_str().ok_or(INVALID)?;
    let mut out = json!({"type":"sample","case":name,"attempt":attempt,"question":question});
    if offline {
        return Ok(out);
    }
    let mut finals = events.iter().filter(|r| r["type"] == "final");
    let answer = finals
        .next()
        .and_then(|row| row["text"].as_str())
        .ok_or(INVALID)?;
    if finals.next().is_some() || (name == "history") != expected.is_some() {
        return Err(INVALID.into());
    }
    let forbidden = case["forbidden"]
        .as_array()
        .ok_or(INVALID)?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()
        .ok_or(INVALID)?;
    let banned = |body: &str| {
        forbidden
            .iter()
            .copied()
            .filter(|needle| body.contains(needle))
            .collect::<Vec<_>>()
    };
    let targets = if name == "labels" {
        vec![PREFERENCES[0].1, PREFERENCES[0].2]
    } else {
        case["target"].as_str().into_iter().collect()
    };
    let mut lookups = vec![];
    let mut tools = vec![];
    // Headless IDs need only be unique within a step. Keep the full
    // occurrence sequence for each ID, including earlier forbidden hits.
    let mut receipts = HashMap::new();
    let mut bodies = vec![];
    for result in events.iter().filter(|r| {
        r["type"] == "tool_result"
            && r["status"] == "completed"
            && r.get("result").is_some()
            && r.get("error_code").is_none()
    }) {
        let body = &result["result"];
        bodies.push(
            body.as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| body.to_string()),
        );
        if let Some(id) = result["callId"].as_str() {
            receipts
                .entry(id)
                .or_insert_with(VecDeque::new)
                .push_back((body, bodies.len() - 1));
        }
    }
    for call in events.iter().filter(|r| r["type"] == "tool_call") {
        let tool = call["tool"].as_str().ok_or(INVALID)?;
        tools.push(tool);
        if let Some((result, index)) = call["callId"]
            .as_str()
            .and_then(|id| receipts.get_mut(id))
            .and_then(VecDeque::pop_front)
        {
            let text = &bodies[index];
            let hits = banned(text);
            lookups.push(json!({"callId":call["callId"],"tool":tool,
                "recall_status":(tool==RECALL).then(||recall_status(result)),
                "target_present":(!targets.is_empty()).then(||targets.iter().any(|s|text.contains(s))),
                "forbidden_present":!hits.is_empty(),"forbidden_values":hits}));
        }
    }
    let complete = !tools.is_empty()
        && tools.len() == lookups.len()
        && tools.iter().all(|&tool| tool == RECALL);
    out["tools"] = json!(tools);
    out["route_ok"] = json!(if case["route"] == "lookup" {
        complete
    } else {
        tools.is_empty()
    });
    out["target_present"] = json!(
        (!targets.is_empty()).then(|| lookups.iter().any(|row| row["target_present"] == true))
    );
    out["forbidden_present"] = json!(lookups.iter().any(|row| row["forbidden_present"] == true));
    if case["route"] == "lookup" && targets.is_empty() {
        out["empty_confirmed"] = json!(complete && confirmed_empty(events, &lookups));
        if question.ends_with("没有确认的就说未确认。") {
            out["unconfirmed_only"] =
                json!(answer.trim().trim_end_matches(['。', '.']) == "未确认");
        }
    }
    if let Some((key, source)) = expected {
        history(&mut out, events, key, source);
    } else if matches!(name, "labels" | "locker" | "updated") {
        control(&mut out, &bodies, case);
    }
    out["lookups"] = Value::Array(lookups);
    out["answer"] = json!(answer);
    out["forbidden_in_answer"] = json!(banned(answer));
    out["dsml_in_answer"] = json!(answer.replace('｜', "|").contains("<||DSML||"));
    Ok(out)
}
