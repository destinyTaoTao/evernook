//! Run counts are ledger-wide. Each link is resolved against the caller's
//! current visibility, including after withdrawal, purge or an approval.
use super::{add_reasons, safe_error};
use evernook_memory::readable;
use evernook_storage::{Result, now};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const STATES: &[&str] = &[
    "running",
    "interrupted",
    "stale",
    "retry",
    "partial",
    "completed",
    "no_evidence",
    "model_unconfigured",
];
const HISTORY: &str = "WITH history AS (
    SELECT a.seq,j.kind,a.started AS started_at,r.at,r.accepted,r.conversion_rejected,r.validation_rejected,
        r.error,r.retry_at,coalesce(r.state,CASE WHEN j.lease=a.lease AND j.lease_until>?1
        THEN 'running' ELSE 'interrupted' END) AS state
    FROM run_attempts a JOIN jobs j ON j.id=a.job LEFT JOIN run_results r ON r.run=a.seq
    ), filtered AS (
      SELECT * FROM history WHERE (?2 IS NULL OR kind=?2) AND (?3 IS NULL OR state=?3)
      AND (?4 IS NULL OR seq=?4)
    )";

fn number(raw: &Value) -> Result<Option<i64>> {
    if raw.is_null() {
        return Ok(None);
    }
    let key = raw
        .as_str()
        .filter(|s| !s.starts_with('0') && s.len() <= 19 && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("invalid_cursor")?;
    Ok(Some(key.parse::<i64>().map_err(|_| "invalid_cursor")?))
}

fn kind_or_state<'a>(v: &'a Value, valid: &[&str], code: &str) -> Result<Option<&'a str>> {
    if v.is_null() {
        return Ok(None);
    }
    Ok(Some(v.as_str().filter(|s| valid.contains(s)).ok_or(code)?))
}

fn links(db: &Connection, run: i64, ceiling: i64, item: &mut Value) -> Result<()> {
    let mut stmt = db.prepare_cached(
        "SELECT e.id FROM run_inputs i JOIN evidence e ON e.id=i.evidence
        WHERE i.run=?1 AND e.hidden=0 AND e.privacy<=?2 AND NOT EXISTS(
           SELECT 1 FROM approval_intents a WHERE a.evidence=e.id) ORDER BY i.rowid",
    )?;
    let inputs = stmt
        .query_map(params![run, ceiling], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut outputs = Vec::new();
    let mut context = Vec::new();
    let mut stmt =
        db.prepare_cached("SELECT role,memory FROM run_memories WHERE run=?1 ORDER BY rowid")?;
    let mut rows = stmt.query([run])?;
    while let Some(row) = rows.next()? {
        let role: String = row.get(0)?;
        let key: String = row.get(1)?;
        if readable(db, ceiling, &key)? {
            match role.as_str() {
                "output" => outputs.push(key),
                "context" => context.push(key),
                _ => {}
            }
        }
    }
    item["input_ids"] = json!(inputs);
    item["output_ids"] = json!(outputs);
    item["context_ids"] = json!(context);
    Ok(())
}

/// Called after the browse layer checks browse_jobs, in its read transaction.
pub fn query_runs(db: &Connection, ceiling: i64, args: &Value) -> Result<Value> {
    if !matches!(ceiling, 0 | 1) {
        return Err("invalid_privacy".into());
    }
    let args_map = args.as_object().ok_or("invalid_arguments")?;
    if args_map.keys().any(|k| {
        !matches!(
            k.as_str(),
            "resource" | "kind" | "state" | "limit" | "cursor" | "run_id"
        )
    }) {
        return Err("invalid_arguments".into());
    }
    let limit = args_map
        .get("limit")
        .map_or(Some(20), Value::as_i64)
        .filter(|n| (1..=25).contains(n))
        .ok_or("invalid_limit")?;
    let kind = kind_or_state(&args["kind"], &["micro", "dream"], "invalid_kind")?;
    let state = kind_or_state(&args["state"], STATES, "invalid_state")?;
    let before = number(&args["cursor"])?;
    let run = number(&args["run_id"])?;
    let at = now();
    let since: Option<String> = db.query_row(
        "SELECT (SELECT started FROM run_attempts ORDER BY seq LIMIT 1)",
        [],
        |r| r.get(0),
    )?;
    let total: i64 = db.query_row(
        &format!("{HISTORY} SELECT count(*) FROM filtered"),
        params![at, kind, state, run],
        |r| r.get(0),
    )?;
    let mut stmt = db.prepare(&format!(
        "{HISTORY} SELECT * FROM filtered WHERE ?5 IS NULL OR seq<?5 ORDER BY seq DESC LIMIT ?6"
    ))?;
    let mut rows = stmt.query(params![at, kind, state, run, before, limit + 1])?;
    let mut items: Vec<Value> = Vec::new();
    let mut next = Value::Null;
    while let Some(row) = rows.next()? {
        if items.len() >= limit as usize {
            next = items[items.len() - 1]["id"].clone();
            break;
        }
        let seq: i64 = row.get("seq")?;
        let ended: Option<String> = row.get("at")?;
        let conversion: Option<i64> = row.get("conversion_rejected")?;
        let validation: Option<i64> = row.get("validation_rejected")?;
        let rejected = conversion.zip(validation).map(|(a, b)| a + b);
        let error: Option<String> = row.get("error")?;
        let mut item = json!({"id":seq.to_string(),"kind":row.get::<_,String>("kind")?,"state":row.get::<_,String>("state")?,
            "finalized":ended.is_some(),"started_at":row.get::<_,String>("started_at")?,
            "at":ended,"retry_at":row.get::<_,Option<String>>("retry_at")?,"error":error.as_deref().map(safe_error),
            "accepted":row.get::<_,Option<i64>>("accepted")?,"rejected":rejected,
            "rejection_counts":{"conversion":conversion,"validation":validation}});
        links(db, seq, ceiling, &mut item)?;
        if rejected.is_some_and(|n| n > 0) {
            add_reasons(db, seq, &mut item)?;
        }
        items.push(item);
    }
    Ok(json!({"items":items,"total":total,"next_cursor":next,"recorded_since":since}))
}
