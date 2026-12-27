//! Separate numeric owner diary. Unknown values stay absent, never zero-filled.
use crate::{
    activity::activity,
    trial::{Trial, folder},
};
use chrono::{Days, NaiveDate};
use evernook_storage::{Result, create_private_file, verify_private_file};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

const DAYS: u64 = 14;
const METRICS: &[&str] = &[
    "asked",
    "correct",
    "missed",
    "irrelevant",
    "stale",
    "corrections",
    "useful",
    "omitted",
    "wrong",
    "duplicates",
    "merges",
    "minutes",
    "extra",
    "absent",
];
const CHECKS: &[&str] = &[
    "paired", "replay", "recall", "change", "previous", "display", "quiet", "source",
];
const INVALID: &str = "invalid_daily_review";

fn validate(fields: &Value) -> Result<()> {
    let fields = fields
        .as_object()
        .filter(|v| !v.is_empty())
        .ok_or(INVALID)?;
    for (key, value) in fields {
        let valid = if METRICS.contains(&key.as_str()) {
            value.as_u64().is_some_and(|n| n <= 9999)
        } else {
            CHECKS.contains(&key.as_str())
                && matches!(value.as_str(), Some("通过" | "异常" | "未发生"))
        };
        if !valid {
            return Err(INVALID.into());
        }
    }
    if fields.contains_key("asked") != fields.contains_key("correct") {
        return Err(INVALID.into());
    }
    for key in ["correct", "missed", "irrelevant", "stale"] {
        if fields.get(key).and_then(Value::as_u64) > fields.get("asked").and_then(Value::as_u64) {
            return Err(INVALID.into());
        }
    }
    Ok(())
}

pub fn parse_day(raw: &str) -> Result<NaiveDate> {
    raw.parse::<NaiveDate>()
        .ok()
        .filter(|d| d.to_string() == raw)
        .ok_or_else(|| "invalid_trial_date".into())
}

fn in_window(start: NaiveDate, date: NaiveDate) -> bool {
    (0..DAYS as i64).contains(&(date - start).num_days())
}

type Entries = BTreeMap<NaiveDate, (i64, Value)>;

fn diary<T>(
    trial: &Trial,
    first: Option<NaiveDate>,
    body: impl FnOnce(&Connection, Option<NaiveDate>, Entries) -> Result<T>,
) -> Result<T> {
    let dir = trial.root.join("trial-checks");
    folder(&dir)?;
    let path = dir.join("daily.sqlite3");
    if !path.try_exists()? {
        match create_private_file(&path) {
            Err(e) if e.0 == "already_exists" => {}
            other => drop(other?),
        }
    }
    verify_private_file(&path)?;
    for suffix in ["-journal", "-wal", "-shm"] {
        let child = dir.join(format!("daily.sqlite3{suffix}"));
        if let Err(e) = verify_private_file(&child)
            && e.0 != "not_found"
        {
            return Err(e);
        }
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(3))?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
    )?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS trial(id INTEGER PRIMARY KEY,ledger TEXT,start TEXT);
         CREATE TABLE IF NOT EXISTS reviews(day TEXT PRIMARY KEY,revision INTEGER,values_json TEXT);")?;
    let stored: Option<(String, String)> = tx
        .query_row("SELECT ledger,start FROM trial WHERE id=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let start = match stored {
        Some((identity, _)) if identity != trial.book.identity => {
            return Err("trial_ledger_changed".into());
        }
        Some((_, raw)) => Some(parse_day(&raw)?),
        None => {
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM reviews)", [], |r| {
                r.get::<_, bool>(0)
            })? {
                return Err(INVALID.into());
            }
            if let Some(day) = first {
                tx.execute(
                    "INSERT INTO trial VALUES(1,?,?)",
                    params![trial.book.identity, day.to_string()],
                )?;
            }
            first
        }
    };
    let mut entries = Entries::new();
    {
        let mut query = tx.prepare("SELECT day,revision,values_json FROM reviews")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let raw: String = row.get(0)?;
            let day = parse_day(&raw)?;
            let revision: i64 = row.get(1)?;
            let fields: Value =
                serde_json::from_str(row.get_ref(2)?.as_str().map_err(|_| INVALID)?)?;
            if revision <= 0 || !start.is_some_and(|first| in_window(first, day)) {
                return Err(INVALID.into());
            }
            validate(&fields)?;
            entries.insert(day, (revision, fields));
        }
    }
    let result = body(&tx, start, entries)?;
    tx.commit()?;
    Ok(result)
}

fn increment(value: &mut Value, n: u64) {
    *value = json!(value.as_u64().unwrap_or(0) + n);
}

fn summary(entries: &Entries) -> Value {
    let mut totals = json!({});
    let mut recorded = json!({});
    let mut checks = json!({});
    for (_, fields) in entries.values() {
        for &key in METRICS {
            if let Some(n) = fields[key].as_u64() {
                increment(&mut totals[key], n);
                increment(&mut recorded[key], 1);
            }
        }
        for &key in CHECKS {
            if let Some(choice) = fields[key].as_str() {
                increment(&mut checks[key][choice], 1);
            }
        }
    }
    let accuracy = totals["asked"]
        .as_u64()
        .filter(|n| *n != 0)
        .map(|n| totals["correct"].as_u64().unwrap_or(0) as f64 / n as f64);
    json!({"totals":totals,"recorded_days":recorded,"checks":checks,"accuracy":accuracy})
}

pub fn days(trial: &Trial, today: NaiveDate) -> Result<Value> {
    let mut counts = activity(&trial.book)?;
    let first = counts
        .iter()
        .find(|(day, c)| **day <= today && c.contains_key("user"))
        .map(|(day, _)| *day);
    diary(trial, first, |_, start, entries| {
        let mut days = Vec::new();
        if let Some(start) = start {
            for i in 0..DAYS {
                let day = start
                    .checked_add_days(Days::new(i))
                    .ok_or("invalid_trial_date")?;
                let (revision, values) = entries.get(&day).cloned().unwrap_or((0, json!({})));
                days.push(
                    json!({"day":day.to_string(),"activity":counts.remove(&day).unwrap_or_default(),
                    "revision":revision,"values":values}),
                );
            }
        }
        Ok(json!({"start":start.map(|d|d.to_string()),"days":days,"summary":summary(&entries)}))
    })
}

pub fn save(
    trial: &Trial,
    day: NaiveDate,
    expected: i64,
    fields: Value,
    today: NaiveDate,
) -> Result<Value> {
    validate(&fields)?;
    diary(trial, None, |db, start, entries| {
        if day > today || !start.is_some_and(|first| in_window(first, day)) {
            return Err("outside_trial_window".into());
        }
        if entries.get(&day).map_or(0, |(revision, _)| *revision) != expected {
            return Err("review_conflict".into());
        }
        let revision = expected.checked_add(1).ok_or(INVALID)?;
        db.execute(
            "INSERT INTO reviews VALUES(?,?,?) ON CONFLICT(day) DO UPDATE SET
             revision=excluded.revision,values_json=excluded.values_json",
            params![day.to_string(), revision, fields.to_string()],
        )?;
        Ok(json!({"day":day.to_string(),"revision":revision}))
    })
}
