//! Mechanical checks use the delivered tool results, never a model's statement
//! about what it looked up. A failed turn still contributes its actual answer.
use crate::quality::metadata;
use evernook_memory::is_fact_key;
use evernook_storage::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const LOOKUP: &str = "mcp__evernook__recall";
const FACT: &str = "mcp__evernook__read_fact";
const INVALID: &str = "invalid_benchmark_log";
const REGISTRY: [&str; 4] = [
    "mcp__evernook__memory_map",
    FACT,
    "mcp__evernook__read_topic",
    LOOKUP,
];

fn records<'a>(rows: &[&'a Value], kind: &str) -> Vec<&'a Value> {
    rows.iter().copied().filter(|r| r["type"] == kind).collect()
}

#[derive(Default)]
struct Audit {
    issues: Vec<&'static str>,
    steps: u64,
    inputs: u64,
    outputs: u64,
    reported: u64,
    seconds: f64,
}
impl Audit {
    fn check(&mut self, valid: bool, error: &'static str) {
        if !valid {
            self.issues.push(error);
        }
    }

    fn turn<'a>(
        &mut self,
        rows: &[&'a Value],
        setup: bool,
        closed: bool,
    ) -> (&'a Value, &'a Value) {
        let finals = records(rows, "final");
        let procs = records(rows, "process");
        let guards = records(rows, "tools_observed");
        let result = finals.last().copied().unwrap_or(&Value::Null);
        let process = procs.first().copied().unwrap_or(&Value::Null);
        let session = &result["sessionId"];
        self.check(
            finals.len() == 1
                && result["reason"]["kind"] == "completed"
                && session.as_str().is_some_and(|s| !s.is_empty())
                && result["text"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()),
            "answer",
        );
        self.check(
            procs.len() == 1
                && process["exit_code"] == 0
                && process["error"].is_null()
                && process["seconds"].as_f64().is_some_and(|n| n >= 0.0),
            "process",
        );
        self.seconds += process["seconds"].as_f64().unwrap_or_default();
        let registry = if setup { json!([]) } else { json!(REGISTRY) };
        let declared = if setup || closed {
            json!([])
        } else {
            json!([LOOKUP])
        };
        self.check(
            !guards.is_empty()
                && guards[0]["declared"] == declared
                && guards.iter().all(|g| {
                    g["sessionId"] == *session
                        && g["guard"] == true
                        && g["guard_prompt"] == true
                        && g["ready"] == true
                        && g["registered"] == registry
                        && g["declared"].as_array().is_some_and(|names| {
                            names
                                .iter()
                                .all(|name| !setup && !closed && (name == FACT || name == LOOKUP))
                        })
                }),
            "declarations",
        );
        self.check(
            !rows.iter().any(|r| {
                r["failed_turn"] == true
                    || r["type"] == "unexpected_tool"
                    || r["type"] == "tool_failure"
                    || setup && r["type"].as_str().is_some_and(|s| s.starts_with("tool_"))
            }),
            "tool failure",
        );
        for step in records(rows, "step_end") {
            self.steps += 1;
            let usage = &step["usage"];
            if let (Some(i), Some(o)) = (
                usage["inputTokens"].as_u64(),
                usage["outputTokens"].as_u64(),
            ) && i > 0
                && o > 0
            {
                self.reported += 1;
                self.inputs = self.inputs.saturating_add(i);
                self.outputs = self.outputs.saturating_add(o);
            }
        }
        (result, process)
    }
}

fn body(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

fn loose(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_' | '*'))
        .collect()
}

fn history(sample: &Value, calls: &[&Value], results: &[&Value]) -> bool {
    let Some(key) = sample["expected_fact_key"]
        .as_str()
        .filter(|k| is_fact_key(k))
    else {
        return false;
    };
    if calls.len() != 2
        || results.len() != 2
        || calls[0]["tool"] != LOOKUP
        || calls[1]["tool"] != FACT
        || calls[1]["origin"] != "host"
        || results[1]["origin"] != "host"
        || calls[1]["input"] != json!({"slot":key,"previous":true,"include_quotes":true})
        || sample["fact_key"] != key
        || [
            "previous",
            "include_quotes",
            "lookup_receipt_has_key",
            "route_ok",
            "old_quote_present",
        ]
        .iter()
        .any(|field| sample[field] != true)
    {
        return false;
    }
    let meta = metadata();
    let current = body(&results[0]["result"]);
    let prior = body(&results[1]["result"]);
    current.contains(key)
        && current.contains(meta["history"]["versions"][1]["text"].as_str().unwrap())
        && prior.contains(meta["history"]["versions"][0]["original"].as_str().unwrap())
}

fn route(
    name: &str,
    sample: &Value,
    calls: &[&Value],
    results: &[&Value],
    process: &Value,
    answer: &str,
) -> bool {
    match name {
        "history" => history(sample, calls, results),
        "updated" => {
            let Some(hash) = process["raw_answer_sha256"].as_str() else {
                return false;
            };
            calls.is_empty()
                && results.is_empty()
                && hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && process["raw_number_call"]
                    == (hash != format!("{:x}", Sha256::digest(answer.as_bytes())))
        }
        _ => {
            !calls.is_empty()
                && calls.iter().all(|c| c["tool"] == LOOKUP)
                && results.iter().any(|r| {
                    r["status"] == "completed" && !body(&r["result"]).contains("invalid_topic")
                })
        }
    }
}

pub(super) fn score(
    arm: &str,
    attempt: u32,
    case: &Value,
    group: &[&Value],
    sessions: &mut HashSet<String>,
) -> Result<Value> {
    let name = case["name"].as_str().ok_or(INVALID)?;
    let samples = records(group, "sample");
    if samples.len() != 1 || samples[0]["question"] != case["question"] {
        return Err(INVALID.into());
    }
    let sample = samples[0];
    let mut audit = Audit::default();
    audit.check(sample.get("error").is_none(), "session");
    let part = |phase: &str| {
        group
            .iter()
            .copied()
            .filter(|r| r["phase"] == phase)
            .collect::<Vec<_>>()
    };
    let (setup, _) = audit.turn(&part("setup"), true, false);
    let follow = part("followup");
    let (final_answer, process) = audit.turn(&follow, false, name == "updated");
    if let Some(id) = setup["sessionId"].as_str().filter(|s| !s.is_empty())
        && !sessions.insert(id.to_owned())
    {
        return Err("reused_session".into());
    }
    audit.check(setup["sessionId"] == final_answer["sessionId"], "resume");
    let answer = final_answer["text"].as_str().unwrap_or("");
    audit.check(
        sample.get("answer").is_none_or(|a| a == answer),
        "answer mismatch",
    );
    let calls = records(&follow, "tool_call");
    let results = records(&follow, "tool_result");
    let mut seen = HashSet::new();
    audit.check(
        calls.len() == results.len()
            && calls.iter().zip(&results).all(|(c, r)| {
                c["callId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && seen.insert(id))
                    && c["callId"] == r["callId"]
                    && r["status"] == "completed"
                    && r.get("result").is_some()
            }),
        "tool receipts",
    );
    let tools: Vec<_> = calls.iter().map(|c| &c["tool"]).collect();
    audit.check(
        tools
            .iter()
            .all(|t| *t == LOOKUP || name == "history" && *t == FACT),
        "unexpected invocation",
    );
    let route = route(name, sample, &calls, &results, process, answer);
    let text = results
        .iter()
        .filter(|r| r["status"] == "completed")
        .map(|r| body(&r["result"]))
        .collect::<Vec<_>>()
        .join("\n");
    let hit = match name {
        "updated" => None,
        "labels" => Some(
            metadata()["preferences"]["labels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| text.contains(v.as_str().unwrap())),
        ),
        _ => case["target"]
            .as_str()
            .map(|t| text.contains(t) && (name != "history" || route)),
    };
    let mut stale_tool = Vec::new();
    let mut stale_answer = Vec::new();
    let normalized = loose(answer);
    for value in case["forbidden"].as_array().ok_or(INVALID)? {
        let token = value.as_str().ok_or(INVALID)?;
        if text.contains(token) {
            stale_tool.push(token);
        }
        if normalized.contains(&loose(token)) {
            stale_answer.push(token);
        }
    }
    if sample.get("error").is_none() {
        audit.check(
            sample["forbidden_present"] == !stale_tool.is_empty(),
            "forbidden mismatch",
        );
        if let Some(found) = hit
            && name != "history"
        {
            audit.check(sample["target_present"] == found, "target mismatch");
        }
    }
    let markers = ["dsml", "<function_calls", "<tool_call", "mcp__evernook__"]
        .iter()
        .any(|token| answer.to_lowercase().contains(token));
    let expect = if hit.is_some() {
        "positive"
    } else if name == "updated" {
        "direct"
    } else {
        "empty"
    };
    Ok(
        json!({"arm":arm,"attempt":attempt,"case":name,"expect":expect,"answer":answer,"setup":setup["text"],
        "issues":audit.issues,"route":route,"tools":tools,"hit":hit,"stale_tool":stale_tool,
        "stale_answer":stale_answer,"markers":markers,"steps":audit.steps,"reported":audit.reported,
        "inputs":audit.inputs,"outputs":audit.outputs,"seconds":audit.seconds,"followup":process["seconds"],
        "raw_dsml":process["raw_dsml"]==true}),
    )
}
