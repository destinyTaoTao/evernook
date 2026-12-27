//! Whitelist projected dsh events before writing any quality log.
#[cfg(test)]
mod tests;

mod failed;
mod history;
pub(super) use failed::diagnostics;
mod native;
mod sample;
use evernook_storage::Result;
pub use sample::sample;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const RECALL: &str = "mcp__evernook__recall";
const READ_FACT: &str = "mcp__evernook__read_fact";
const READ_TOPIC: &str = "mcp__evernook__read_topic";
const TOOLS: [&str; 4] = ["mcp__evernook__memory_map", READ_FACT, READ_TOPIC, RECALL];
const INVALID: &str = "invalid_dsh_protocol";
const WRONG_SESSION: &str = "dsh_session_mismatch";
const GUARD: &str = "guard_unconfirmed";
const NOT_ALLOWED: &str = "unexpected_tool";

fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|b| *b == b'\n' || *b == b'\r')
        .filter(|line| !line.is_empty())
}

fn record(bytes: &[u8]) -> Result<Value> {
    let row: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if !row.is_object() {
        return Err(INVALID.into());
    }
    Ok(row)
}

fn closed(access: &str) -> bool {
    matches!(access, "direct" | "clarify" | "number")
}

fn permitted(access: &str, tool: &str) -> bool {
    match access {
        "all" | "browse" => TOOLS.contains(&tool),
        "targeted" => matches!(tool, RECALL | READ_FACT),
        "history" | "current" => tool == RECALL,
        _ => false,
    }
}

fn guards(stderr: &[u8], access: &str, session: &str) -> Result<Vec<Value>> {
    let mut rows = vec![];
    let expected = if access == "setup" {
        json!([])
    } else {
        json!(TOOLS)
    };
    for line in lines(stderr).filter_map(|line| line.strip_prefix(b"EVERNOOK_NATIVE_OBSERVATION "))
    {
        let marker = record(line)?;
        let declared = marker["declared"].as_array().ok_or(GUARD)?;
        if marker["sessionId"] != session {
            return Err(WRONG_SESSION.into());
        }
        if marker["ready"] != true
            || marker["guard"] != true
            || marker["guard_prompt"] != true
            || marker["registered"] != expected
            || rows.is_empty()
                && matches!(access, "targeted" | "current")
                && marker["declared"] != json!([RECALL])
            || declared
                .iter()
                .any(|name| !name.as_str().is_some_and(|s| permitted(access, s)))
            || !declared.windows(2).all(|w| w[0].as_str() < w[1].as_str())
            || access == "all" && marker["declared"] != expected
        {
            return Err(GUARD.into());
        }
        rows.push(
            json!({"type":"tools_observed","sessionId":session,"guard":true,"guard_prompt":true,
            "registered":expected,"declared":declared,"ready":true}),
        );
    }
    if rows.is_empty() {
        return Err(GUARD.into());
    }
    Ok(rows)
}

fn raw_answer(process: &mut Value, stderr: &[u8], access: &str, answer: &str) -> Result<()> {
    let mut hashes =
        lines(stderr).filter_map(|line| line.strip_prefix(b"EVERNOOK_NATIVE_RAW_ANSWER_SHA256 "));
    let hash = hashes
        .next()
        .filter(|bytes| {
            bytes.len() == 64
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .filter(|_| hashes.next().is_none())
        .and_then(|b| std::str::from_utf8(b).ok());
    if let Some(hash) = hash {
        process["raw_answer_sha256"] = json!(hash);
    }
    if closed(access) {
        let hash = hash.ok_or("unconfirmed_model_answer")?;
        let changed = hash != format!("{:x}", Sha256::digest(answer.as_bytes()));
        if access == "direct" && changed {
            return Err("modified_model_answer".into());
        }
        if access == "number" {
            let raw_call = process["raw_dsml"] == true
                && lines(stderr)
                    .filter(|line| *line == b"EVERNOOK_NATIVE_NUMBER_CALL")
                    .count()
                    == 1;
            if raw_call != changed {
                return Err("number_fallback_mismatch".into());
            }
            process["raw_number_call"] = json!(raw_call);
        }
    }
    Ok(())
}

/// Return the public log rows for one successfully validated turn. Errors
/// contain only local codes, never an untrusted event, query or credential.
pub fn observe_turn(meta: &Value, stdout: &[u8], stderr: &[u8]) -> Result<Vec<Value>> {
    let access = meta["access"].as_str().ok_or(INVALID)?;
    let offline = meta["offline"].as_bool().ok_or(INVALID)?;
    let seconds = meta["seconds"]
        .as_f64()
        .filter(|v| *v >= 0. && v.is_finite())
        .ok_or(INVALID)?;
    let setup = match meta["phase"].as_str() {
        Some("setup") if access == "setup" && meta["session"].is_null() => true,
        Some("followup")
            if matches!(
                access,
                "all" | "browse" | "targeted" | "current" | "history"
            ) || closed(access) =>
        {
            false
        }
        _ => return Err(INVALID.into()),
    };
    if !matches!(meta["attempt"].as_u64(), Some(1 | 2))
        || meta["case"].as_str().is_none_or(str::is_empty)
    {
        return Err(INVALID.into());
    }
    if meta["exit_code"].is_null() {
        return Err("dsh_timeout".into());
    }
    if meta["exit_code"] != 0 {
        return Err("dsh_process_failed".into());
    }
    let mut stream = native::project(stdout, access)?;
    let final_row = stream
        .events
        .last()
        .filter(|row| row["type"] == "final" && row["reason"]["kind"] == "completed")
        .ok_or("incomplete_dsh_response")?;
    let session = final_row["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(WRONG_SESSION)?
        .to_owned();
    let answer = final_row["text"].as_str().ok_or(INVALID)?.to_owned();
    if !setup && meta["session"] != session {
        return Err(WRONG_SESSION.into());
    }
    if setup
        && ["展签", "字数", "排序", "评分", "清单"]
            .iter()
            .any(|cue| answer.contains(cue))
    {
        return Err("unexpected_setup_response".into());
    }
    let mut rows = guards(stderr, access, &session)?;
    let mut process =
        json!({"type":"process","seconds":(seconds*100.).round_ties_even()/100.,"exit_code":0});
    if lines(stderr).any(|line| line == b"EVERNOOK_NATIVE_DSML") {
        process["raw_dsml"] = json!(true);
    }
    let live = !setup && !offline;
    if access == "history" {
        if live {
            process["history_proposals"] = history::proposals(&stream, stderr, &session)?;
        }
        history::join(&mut stream, stderr, &session)?;
    }
    if live && (closed(access) || matches!(access, "history" | "current")) {
        raw_answer(&mut process, stderr, access, &answer)?;
    }
    rows.extend(stream.events);
    rows.push(process);
    for row in &mut rows {
        for key in ["case", "attempt", "phase"] {
            row[key] = meta[key].clone();
        }
    }
    Ok(rows)
}
