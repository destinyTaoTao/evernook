//! Offline replay of the frozen #329 follow-up recall arguments. The logged
//! result is scored independently and is never fed into a newly seeded ledger.
use crate::quality::{cases, metadata, seed};
use evernook_memory::{compact_context, context, render_recall_markdown};
use evernook_storage::{Ledger, Result};
use serde_json::{Value, json};

const INVALID: &str = "invalid_replay_log";

fn project(ledger: &Ledger, token: &str, input: &Value) -> Result<String> {
    // Accept only the MCP recall schema. In particular, never forward caller
    // overrides for egress, profile matching, or remote embeddings.
    let mut args = input.as_object().ok_or("invalid_arguments")?.clone();
    if !input["query"].is_string()
        || !args.iter().all(|(key, value)| match key.as_str() {
            "query" => value.is_string(),
            "topic" => value.is_string() || value.is_null(),
            "deep" => value.is_boolean(),
            "budget" => value.as_u64().is_some_and(|n| (512..=65536).contains(&n)),
            "format" => matches!(value.as_str(), Some("markdown" | "json")),
            _ => false,
        })
    {
        return Err("invalid_arguments".into());
    }
    let budget = input["budget"].as_u64().unwrap_or(16384) as usize;
    args.remove("format");
    args.insert("budget".into(), json!(budget));
    args.insert("matched_profiles".into(), json!(true));
    args.insert("egress".into(), json!(true));
    let bundle = match context(ledger, token, &Value::Object(args), &[]) {
        Ok(value) => value,
        Err(error) if error.0 == "invalid_topic" => return Ok(String::new()),
        Err(error) => return Err(error),
    };
    Ok(if input["format"] == "markdown" {
        render_recall_markdown(&bundle, budget, None).0
    } else {
        compact_context(&bundle).to_string()
    })
}

fn strings(values: &Value) -> Result<Vec<&str>> {
    values
        .as_array()
        .ok_or(INVALID)?
        .iter()
        .map(|s| s.as_str().ok_or_else(|| INVALID.into()))
        .collect()
}

pub fn replay(sources: &[(String, u32, Vec<Value>)]) -> Result<Vec<Value>> {
    let expected = [
        ("baseline", 1),
        ("baseline", 2),
        ("candidate", 1),
        ("candidate", 2),
    ];
    if sources.len() != expected.len()
        || expected.into_iter().any(|(arm, n)| {
            !sources
                .iter()
                .any(|(source, attempt, _)| source == arm && *attempt == n)
        })
    {
        return Err(INVALID.into());
    }
    let mut out = Vec::new();
    let meta = metadata();
    for case in cases() {
        let name = case["name"].as_str().ok_or(INVALID)?;
        let followup = |row: &Value| row["case"] == name && row["phase"] == "followup";
        if name == "updated" || !sources.iter().flat_map(|(_, _, rows)| rows).any(followup) {
            continue;
        }
        let temp = tempfile::tempdir()?;
        let ledger = Ledger::create(temp.path().join("db"))?;
        let history = seed(&ledger, name)?;
        let token = ledger.pair("replay", &["recall"])?;
        let targets = if name == "labels" {
            strings(&meta["preferences"]["labels"])?
        } else if history.is_some() {
            // recall surfaces the current fact. The separate read_fact step
            // (and only that step) requests its predecessor.
            vec!["溪畔 J73"]
        } else {
            case["target"].as_str().into_iter().collect()
        };
        let forbidden = strings(&case["forbidden"])?;
        let inclusion = |text: &str| {
            json!([
                (!targets.is_empty()).then(|| targets.iter().any(|t| text.contains(t))),
                forbidden
                    .iter()
                    .filter(|t| text.contains(**t))
                    .collect::<Vec<_>>()
            ])
        };
        for (source, attempt, rows) in sources {
            let events = rows.iter().filter(|row| followup(row));
            let calls = events
                .clone()
                .filter(|row| row["type"] == "tool_call" && row["tool"] == "mcp__evernook__recall");
            for (index, call) in calls.enumerate() {
                let id = call["callId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or(INVALID)?;
                // Keep the original call ordinal even when an earlier call
                // was interrupted and did not receive a completed response.
                let Some(reply) = events.clone().find(|row| {
                    row["type"] == "tool_result"
                        && row["callId"] == id
                        && row["status"] == "completed"
                }) else {
                    continue;
                };
                let actual = reply["result"].as_str().ok_or(INVALID)?;
                let projected = project(&ledger, &token, &call["input"])?;
                out.push(json!({"source":source,"case":name,"attempt":attempt,"number":index+1,
                    "query":call["input"],"actual":inclusion(actual),"replay":inclusion(&projected)}));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "replay/tests.rs"]
mod tests;
