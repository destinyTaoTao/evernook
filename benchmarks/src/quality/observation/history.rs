//! The provider stream, headless tool execution and host read have separate
//! observers. All three must agree before the historical read enters the log.
use super::{
    NOT_ALLOWED, READ_FACT, RECALL, WRONG_SESSION, lines,
    native::{Stream, position},
    record,
};
use evernook_memory::is_fact_key;
use evernook_storage::Result;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

const INCOMPLETE: &str = "incomplete_history_proposals";
const MARKER: &str = "invalid_history_marker";
const BOUNDARY: &str = "invalid_history_step";

pub(super) fn proposals(stream: &Stream, stderr: &[u8], session: &str) -> Result<Value> {
    // Preserve first appearance order in the emitted telemetry. A stream
    // attempt may have ended early, but it must still have stayed in scope.
    let mut rows = Vec::new();
    let mut order = Vec::new();
    let mut indices = HashMap::new();
    let mut last = HashMap::new();
    for line in lines(stderr).filter_map(|l| l.strip_prefix(b"EVERNOOK_NATIVE_HISTORY_PROPOSALS "))
    {
        let marker = record(line)?;
        if marker["sessionId"] != session {
            return Err(WRONG_SESSION.into());
        }
        let point = position(&marker).ok_or(INCOMPLETE)?;
        let attempt = marker["stream_attempt"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or(INCOMPLETE)?;
        let stage = marker["stage"]
            .as_str()
            .filter(|s| matches!(*s, "raw" | "attempted"))
            .ok_or(INCOMPLETE)?;
        let key = (point, attempt);
        let index = *indices.entry(key).or_insert_with(|| {
            order.push(key);
            rows.push(json!({"turn":point.0,"step":point.1}));
            rows.len() - 1
        });
        let row = &mut rows[index];
        let total = format!("{stage}_tool_calls");
        let recalls = format!("{stage}_recall_calls");
        let count = marker[&total].as_u64().ok_or(INCOMPLETE)?;
        let recalled = marker[&recalls]
            .as_u64()
            .filter(|n| *n <= count)
            .ok_or(INCOMPLETE)?;
        if row.get(&total).is_some() {
            return Err(INCOMPLETE.into());
        }
        if stage == "raw" && count != recalled {
            return Err(NOT_ALLOWED.into());
        }
        row[&total] = json!(count);
        row[&recalls] = json!(recalled);
        if stage == "raw" || count > 0 {
            let field = if stage == "raw" {
                "raw_completed"
            } else {
                "first_call_matches"
            };
            row[field] = json!(marker[field].as_bool().ok_or(INCOMPLETE)?);
        }
        let n = last.entry(point).or_insert(0);
        *n = attempt.max(*n);
    }
    let mut verified = HashSet::new();
    for ((point, attempt), row) in order.into_iter().zip(&mut rows) {
        if last[&point] > 1 {
            row["stream_attempt"] = json!(attempt);
        }
        if attempt > 1 && !indices.contains_key(&(point, attempt - 1)) {
            return Err(INCOMPLETE.into());
        }
        if attempt < last[&point] {
            if row["raw_completed"] != false || row.get("attempted_tool_calls").is_some() {
                return Err(INCOMPLETE.into());
            }
            continue;
        }
        let raw = row["raw_recall_calls"].as_u64().ok_or(INCOMPLETE)?;
        let attempted = row["attempted_tool_calls"].as_u64().ok_or(INCOMPLETE)?;
        let recalls = row["attempted_recall_calls"].as_u64().ok_or(INCOMPLETE)?;
        if !stream.boundaries.iter().any(|(_, p)| *p == point)
            || row["raw_completed"] != true
            || attempted > raw
            || recalls > raw
            || (attempted, recalls) != stream.attempts.get(&point).copied().unwrap_or_default()
        {
            return Err(INCOMPLETE.into());
        }
        if raw > 0 && row["first_call_matches"] != true {
            return Err("first_recall_changed".into());
        }
        row["unattempted_recall_calls"] = json!(raw - recalls);
        verified.insert(point);
    }
    if !stream.attempts.keys().all(|p| verified.contains(p)) {
        return Err(INCOMPLETE.into());
    }
    Ok(Value::Array(rows))
}

pub(super) fn join(stream: &mut Stream, stderr: &[u8], session: &str) -> Result<()> {
    static CALL_ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^evernook-history-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$").unwrap()
    });
    let records = lines(stderr)
        .filter_map(|l| l.strip_prefix(b"EVERNOOK_NATIVE_HISTORY "))
        .map(record)
        .collect::<Result<Vec<_>>>()?;
    let [dispatch, receipt] = records.as_slice() else {
        return Err(MARKER.into());
    };
    if dispatch["sessionId"] != session || receipt["sessionId"] != session {
        return Err(WRONG_SESSION.into());
    }
    if dispatch["status"] != "dispatched" || receipt["status"] != "completed" {
        return Err(MARKER.into());
    }
    let point = position(&dispatch["after"]).ok_or(MARKER)?;
    let call = receipt["callId"]
        .as_str()
        .filter(|s| CALL_ID.is_match(s))
        .ok_or(MARKER)?;
    let lookup = receipt["lookupId"]
        .as_str()
        .filter(|s| !s.is_empty() && *s != call)
        .ok_or(MARKER)?;
    let args = &receipt["input"];
    let slot = args["slot"]
        .as_str()
        .filter(|s| is_fact_key(s))
        .ok_or(MARKER)?;
    let body = receipt["result"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(MARKER)?;
    if Some(point) != position(&receipt["after"])
        || args != &json!({"slot":slot,"previous":true,"include_quotes":true})
    {
        return Err(MARKER.into());
    }

    let mut matches = stream
        .boundaries
        .iter()
        .enumerate()
        .filter(|(_, (_, p))| *p == point);
    let (i, &(end, _)) = matches.next().ok_or(BOUNDARY)?;
    let &(next_end, next_position) = stream.boundaries.get(i + 1).ok_or(BOUNDARY)?;
    if matches.next().is_some()
        || next_position != (point.0, point.1.checked_add(1).ok_or(BOUNDARY)?)
        || stream.events[end + 1..next_end]
            .iter()
            .any(|r| matches!(r["type"].as_str(), Some("tool_call" | "tool_result")))
    {
        return Err(BOUNDARY.into());
    }

    let start = if i == 0 {
        0
    } else {
        stream.boundaries[i - 1].0 + 1
    };
    let recalled = stream.events[start..end]
        .iter()
        .filter(|r| r["callId"] == lookup)
        .collect::<Vec<_>>();
    if !matches!(recalled.as_slice(),[request,reply] if request["type"]=="tool_call"&&request["tool"]==RECALL&&
        reply["type"]=="tool_result"&&reply["result"].as_str().is_some_and(|text|text.contains(slot)))
    {
        return Err("unmatched_history_lookup".into());
    }
    stream.events.splice(
        end + 1..end + 1,
        [
            json!({"type":"tool_call","origin":"host","tool":READ_FACT,"callId":call,"input":args}),
            json!({"type":"tool_result","origin":"host","status":"completed","callId":call,"result":body}),
        ],
    );
    Ok(())
}
