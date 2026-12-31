//! Diagnostics never include model output, transport messages or source text.
use evernook_storage::{Result, now};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
mod history;
pub use history::query_runs;

pub fn safe_error(code: &str) -> &str {
    match code {
        "invalid_model_response"
        | "invalid_model_task"
        | "model_input_too_large"
        | "model_output_truncated"
        | "model_response_too_large"
        | "provider_failed"
        | "provider_key_unavailable"
        | "provider_rate_limited"
        | "provider_timeout"
        | "provider_unconfigured"
        | "unsafe_model_input" => code,
        _ => "model_failed",
    }
}

pub fn draft_error(code: &str) -> &str {
    match code {
        "unsupported_dream_date"
        | "unsupported_merge_subject"
        | "unsupported_merge_parent"
        | "invalid_merge_parent"
        | "incompatible_merge"
        | "invalid_merge"
        | "invalid_evidence"
        | "invalid_topic"
        | "invalid_fact_dependency"
        | "invalid_timestamp"
        | "duplicate_slot"
        | "unsupported_identifier"
        | "fact_revision_conflict"
        | "fact_already_exists"
        | "proposal_revision_conflict"
        | "duplicate_fact"
        | "duplicate_fact_revision"
        | "invalid_change_date"
        | "invalid_correction_date"
        | "fact_user_source_required"
        | "sensitive_draft"
        | "too_many_model_sources"
        | "active_item_missing" => code,
        _ => "invalid_draft",
    }
}

pub fn tier_name(privacy: i64) -> &'static str {
    if privacy == 0 { "normal" } else { "private" }
}
pub fn partitions(db: &Connection, job: &str) -> Result<BTreeMap<i64, String>> {
    let mut stmt = db.prepare("SELECT privacy,state FROM dream_partitions WHERE job=?1")?;
    Ok(stmt
        .query_map([job], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn partition_status(db: &Connection, job: &str) -> Result<Value> {
    let mut result = json!({});
    for (privacy, state) in partitions(db, job)? {
        result[tier_name(privacy)] = Value::String(state);
    }
    Ok(result)
}

fn add_reasons(db: &Connection, run: i64, item: &mut Value) -> Result<()> {
    let mut stmt = db.prepare("SELECT reason,count FROM run_rejections WHERE run=?1")?;
    let mut rows = stmt.query([run])?;
    let mut reasons = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let reason: String = row.get(0)?;
        *reasons
            .entry(draft_error(&reason).to_string())
            .or_insert(0i64) += row.get::<_, i64>(1)?;
    }
    if !reasons.is_empty() {
        item["rejection_reasons"] = json!(reasons);
    }
    Ok(())
}

pub fn job_status(db: &Connection) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT CASE WHEN finished IS NOT NULL THEN 'finished' WHEN lease_until>?1 THEN 'leased'
        WHEN retry>?1 THEN 'retry' ELSE 'queued' END AS stage,count(*) FROM jobs GROUP BY stage",
    )?;
    let jobs = stmt
        .query_map([now()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    let mut recent = Vec::new();
    let mut stmt = db.prepare(
        "SELECT j.id,j.kind,o.state,o.at,o.accepted,o.rejected,o.error
        FROM job_outcomes o JOIN jobs j ON j.id=o.id ORDER BY o.at DESC LIMIT 10",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let state: String = row.get(2)?;
        let at: String = row.get(3)?;
        let rejected: i64 = row.get(5)?;
        let error: Option<String> = row.get(6)?;
        let mut item = json!({"kind":kind,"state":state,"at":at,"accepted":row.get::<_,i64>(4)?,
            "rejected":rejected,"error":error.as_deref().map(safe_error)});
        if rejected > 0 {
            let run: Option<i64> = db.query_row(
                "SELECT max(a.seq) FROM run_attempts a JOIN run_results r ON r.run=a.seq
                WHERE a.job=?1 AND r.at=?2 AND r.state=?3",
                params![key, at, state],
                |r| r.get(0),
            )?;
            if let Some(run) = run {
                add_reasons(db, run, &mut item)?;
            }
        }
        if kind == "dream" {
            item["day"] = json!(key.trim_start_matches("dream:"));
            item["partitions"] = partition_status(db, &key)?;
        }
        recent.push(item);
    }
    Ok(json!({"jobs":jobs,"recent":recent}))
}
