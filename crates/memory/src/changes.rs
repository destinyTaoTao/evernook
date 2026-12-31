//! Per-privacy invalidation cursors. The time fingerprint deliberately reveals
//! neither higher-privacy event dates nor the slots they shadow.
use crate::{
    arguments as args,
    packet::before,
    visibility::{Scope, fact},
};
use evernook_storage::{Result, now};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::Sha256;
use subtle::ConstantTimeEq;

fn signature(key: &[u8], body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts arbitrary key lengths");
    mac.update(body.as_bytes());
    let tag = mac.finalize().into_bytes();
    format!("{:x}", tag)[..32].to_owned()
}

fn token(key: &[u8], tier: i64, seq: i64, clock: &str) -> String {
    let data = format!("{tier}.{seq}.{clock}");
    format!("{}.{}", data, signature(key, &data))
}

fn latest(db: &Connection, tier: i64) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(seq),0) FROM catalog_changes WHERE ceiling=?",
        [tier],
        |r| r.get(0),
    )?)
}

fn pruned_floor(db: &Connection, tier: i64) -> Result<i64> {
    if !db.table_exists(None, "catalog_prune_floor")? {
        return Ok(0);
    }
    Ok(db
        .prepare_cached(
            "SELECT coalesce((SELECT floor FROM catalog_prune_floor WHERE ceiling=?1), 0)",
        )?
        .query_row([tier], |r| r.get(0))?)
}

fn boundary(scope: &Scope<'_>, key: &[u8]) -> Result<String> {
    let mut edge = String::new();
    let db = scope.db;
    for field in ["valid", "expires"] {
        let pending: String = db.query_row(
            &format!(
                "SELECT coalesce(max({field}),'') FROM memories
            WHERE kind='user' AND state='pending' AND base IS NOT NULL
                AND privacy<=? AND {field}>known AND {field}<=?"
            ),
            (scope.ceiling, scope.at),
            |r| r.get(0),
        )?;
        edge = edge.max(pending);
        for tier in [0, 1] {
            let shadow = if tier <= scope.ceiling {
                ""
            } else {
                "AND m.kind='fact' AND EXISTS (SELECT 1 FROM memories p WHERE p.kind=m.kind
                AND p.slot=m.slot AND p.state='active' AND p.privacy=0)"
            };
            let event:String=db.query_row(&format!("SELECT coalesce(max({field}),'') FROM memories m
                WHERE m.privacy=? AND m.state='active' AND m.{field}>m.decided AND m.{field}<=? {shadow}"),
                (tier,scope.at),|r|r.get(0))?;
            edge = edge.max(event);
        }
    }
    // A deleted future version can still invalidate the earlier value at its
    // effective instant. Signal it only to readers who lose a readable fact.
    let mut stmt = db.prepare(
        "SELECT b.slot,b.valid,b.cutoff FROM fact_blocks b
        WHERE b.valid>b.known AND b.valid>? AND b.valid<=? AND EXISTS (
            SELECT 1 FROM memories m WHERE m.kind='fact' AND m.state='active' AND m.slot=b.slot
            AND m.privacy<=? AND m.seq<=b.cutoff AND m.valid<b.valid)
        ORDER BY b.valid DESC",
    )?;
    let mut blocks = stmt.query(params![edge, scope.at, scope.ceiling])?;
    while let Some(row) = blocks.next()? {
        let valid: String = row.get(1)?;
        let Some(prior) = before(&valid) else {
            continue;
        };
        let slot: String = row.get(0)?;
        if let Some(item) = fact(db, &slot, &prior, scope.at, scope.ceiling, false)?
            && item.seq <= row.get::<_, i64>(2)?
        {
            edge = valid;
            break;
        }
    }
    Ok(signature(key, &format!("clock:{edge}")))
}

fn generation(db: &Connection) -> Result<Vec<u8>> {
    Ok(db.query_row("SELECT key FROM catalog_generation", [], |r| r.get(0))?)
}

/// Obtain the initial position on the same transaction as the first page.
pub fn checkpoint(db: &Connection, ceiling: i64) -> Result<String> {
    checkpoint_at(db, ceiling, None)
}

pub(crate) fn checkpoint_at(db: &Connection, ceiling: i64, at: Option<&str>) -> Result<String> {
    args::ceiling(ceiling)?;
    let key = generation(db)?;
    let at = at.map_or_else(now, str::to_owned);
    let scope = Scope::new(db, &at, ceiling, None);
    Ok(token(
        &key,
        ceiling,
        latest(db, ceiling)?,
        &boundary(&scope, &key)?,
    ))
}

pub(crate) fn query(db: &Connection, tier: i64, data: &Value) -> Result<Value> {
    args::fields(data, &["resource"], &["cursor", "limit"])?;
    args::ceiling(tier)?;
    let limit = data
        .get("limit")
        .map_or(Some(50), Value::as_i64)
        .filter(|v| (1..=100).contains(v))
        .ok_or("invalid_limit")?;
    let key = generation(db)?;
    let at = now();
    let scope = Scope::new(db, &at, tier, None);
    let clock = boundary(&scope, &key)?;
    let mut previous = clock.as_str();
    let mut seq = 0;
    let floor = pruned_floor(db, tier)?;
    if !data["cursor"].is_null() {
        let cursor = data["cursor"].as_str().ok_or("invalid_cursor")?;
        let parts = re!(r"^[01]\.(0|[1-9][0-9]{0,18})\.([0-9a-f]{32})\.[0-9a-f]{32}$")
            .captures(cursor)
            .ok_or("invalid_cursor")?;
        seq = parts[1].parse::<i64>().map_err(|_| "invalid_cursor")?;
        previous = parts.get(2).unwrap().as_str();
        let expected = token(&key, tier, seq, previous);
        if !bool::from(expected.as_bytes().ct_eq(cursor.as_bytes()))
            || seq > latest(db, tier)?
            || seq < floor
        {
            return Err("invalid_cursor".into());
        }
    } else if floor > 0 {
        return Err("invalid_cursor".into());
    }
    let mut stmt = db.prepare(
        "SELECT seq,resource,operation,id FROM catalog_changes
        WHERE ceiling=? AND seq>? ORDER BY seq LIMIT ?",
    )?;
    let mut rows = stmt.query((tier, seq, limit + 1))?;
    let mut result = Vec::new();
    let mut more = false;
    while let Some(row) = rows.next()? {
        if result.len() == limit as usize {
            more = true;
            break;
        }
        let resource: String = row.get(1)?;
        let operation: String = row.get(2)?;
        let id: Option<String> = row.get(3)?;
        if resource == "memory" && scope.readable(id.as_deref().unwrap_or_default())?.is_none() {
            result.push(json!({"resource":"projection","operation":"invalidate","id":null}));
        } else {
            result.push(json!({"resource":resource,"operation":operation,"id":id}));
        }
        seq = row.get(0)?;
    }
    Ok(
        json!({"items":result,"next_cursor":token(&key,tier,seq,&clock),"has_more":more,
        "refresh_memories":!result.is_empty() || previous!=clock}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use evernook_storage::{Ledger, capture_local, id};

    #[test]
    fn pruned_floor_rejects_stale_cursors_while_allowing_exact_boundary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ledger = Ledger::create(dir.path().join("book"))?;
        let mut cursors = Vec::new();
        for i in 0..5 {
            ledger.write(|db| {
                capture_local(
                    db,
                    "@notes",
                    &json!({"session": "prune", "source": id(), "role": "user", "text": format!("条目 {i}")}),
                )?;
                Ok(())
            })?;
            cursors.push(ledger.read(|db| checkpoint(db, 0))?);
        }

        // Simulate `prune_catalog_changes(keep_last=2)` keeping seq 4..=5 and recording floor=3.
        ledger.write(|db| {
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS catalog_prune_floor(
                    ceiling INTEGER PRIMARY KEY,
                    floor INTEGER NOT NULL
                 );
                 DELETE FROM catalog_changes WHERE ceiling=0 AND seq<=3;
                 INSERT OR REPLACE INTO catalog_prune_floor(ceiling, floor) VALUES (0, 3);",
            )?;
            Ok(())
        })?;

        ledger.read(|db| {
            // Cursors before the pruned floor (seq 1, 2) and null cursor must fail with invalid_cursor.
            for stale in [&cursors[0], &cursors[1]] {
                let err =
                    query(db, 0, &json!({"resource": "changes", "cursor": stale})).unwrap_err();
                assert_eq!(err.0, "invalid_cursor");
            }
            let err_null = query(db, 0, &json!({"resource": "changes"})).unwrap_err();
            assert_eq!(err_null.0, "invalid_cursor");

            // Exact boundary cursor (seq == floor == 3) still succeeds and replays seq 4, 5.
            let boundary = query(
                db,
                0,
                &json!({"resource": "changes", "cursor": &cursors[2]}),
            )?;
            assert_eq!(boundary["items"].as_array().unwrap().len(), 2);

            // Post-floor cursor (seq == 4) succeeds and replays seq 5.
            let post = query(
                db,
                0,
                &json!({"resource": "changes", "cursor": &cursors[3]}),
            )?;
            assert_eq!(post["items"].as_array().unwrap().len(), 1);
            Ok(())
        })
    }
}
