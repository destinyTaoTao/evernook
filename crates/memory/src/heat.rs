//! A small, disposable hit cache avoids writes in the read transaction.
//! Flush by ledger, restoring a failed batch alongside any intervening hits.
use crate::record::Record;
use chrono::{DateTime, Utc};
use evernook_storage::{Ledger, Result, now};
use rusqlite::Connection;
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex, MutexGuard},
};

type Counters = HashMap<String, u16>;
type Ledgers = HashMap<(PathBuf, String), Counters>;
static PENDING: LazyLock<Mutex<Ledgers>> = LazyLock::new(Mutex::default);

fn pending() -> MutexGuard<'static, Ledgers> {
    PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn key(ledger: &Ledger) -> (PathBuf, String) {
    (ledger.root.clone(), ledger.identity.clone())
}

fn accumulate(ledger: &Ledger, hits: impl IntoIterator<Item = (String, u16)>) {
    let mut all = pending();
    if all.values().map(HashMap::len).sum::<usize>() > 4096 {
        all.clear();
    }
    let bucket = all.entry(key(ledger)).or_default();
    for (id, n) in hits {
        let count = bucket.entry(id).or_default();
        *count = (*count + n).min(64);
    }
}

pub(crate) fn remember(ledger: &Ledger, bundle: &Value) {
    if let Some(items) = bundle["memories"]
        .as_array()
        .filter(|items| !items.is_empty())
    {
        accumulate(
            ledger,
            items
                .iter()
                .filter_map(|item| Some((item["id"].as_str()?.to_owned(), 1))),
        );
    }
}

pub fn flush_heat(ledger: &Ledger) -> Result<()> {
    let Some(batch) = pending().remove(&key(ledger)) else {
        return Ok(());
    };
    let result = ledger.write(|db| {
        let mut update = db.prepare_cached(
            "INSERT INTO recall_heat SELECT ?1,?2,?3 WHERE EXISTS
          (SELECT 1 FROM memories WHERE id=?1) ON CONFLICT(id) DO UPDATE SET
          hits=min(64,hits+excluded.hits),seen=max(seen,excluded.seen)",
        )?;
        let at = now();
        for (id, n) in &batch {
            update.execute((id, n, &at))?;
        }
        Ok(())
    });
    if result.is_err() {
        accumulate(ledger, batch);
    }
    result
}

pub(crate) fn rank(ledger: &Ledger, db: &Connection, records: Vec<Record>) -> Result<Vec<Record>> {
    if records.len() < 2 {
        return Ok(records);
    }
    let keys = serde_json::to_string(&records.iter().map(|m| &m.id).collect::<Vec<_>>())?;
    let saved = db
        .prepare_cached(
            "SELECT id,hits,seen FROM recall_heat WHERE id IN (SELECT value FROM json_each(?))",
        )?
        .query_map([keys], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, i64>(1)?, r.get::<_, String>(2)?),
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let buffered = {
        let all = pending();
        let bucket = all.get(&key(ledger));
        records
            .iter()
            .map(|m| bucket.and_then(|b| b.get(&m.id)).copied().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    let now = Utc::now();
    let decay = |stamp: &str| -> Result<f64> {
        let instant = DateTime::parse_from_rfc3339(stamp).map_err(|_| "invalid_timestamp")?;
        let days = now.signed_duration_since(instant).num_days().max(0);
        Ok(1.0 / (1.0 + days as f64 / 7.0))
    };
    let mut scored = Vec::with_capacity(records.len());
    for (pos, row) in records.into_iter().enumerate() {
        let persisted = if let Some((n, stamp)) = saved.get(&row.id) {
            *n as f64 * decay(stamp)?
        } else {
            0.0
        };
        let count = (persisted + f64::from(buffered[pos])).min(64.0);
        let score = 1.0 / (1 + pos) as f64 + 0.08 * decay(&row.known)? + 0.012 * count.ln_1p();
        scored.push((score, row));
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(scored.into_iter().map(|(_, m)| m).collect())
}
