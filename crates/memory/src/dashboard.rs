//! Normal-only snapshots for the local observer. The application can append
//! privileged job diagnostics inside the same read transaction.
use crate::{
    arguments as args,
    catalog::{DIALOGUE, browse, midnight, query},
    changes::checkpoint_at,
    projection,
    record::{Record, rows},
    visibility::Scope,
};
use chrono::{DateTime, Duration, Local, SecondsFormat};
use evernook_storage::{Ledger, Result, now};
use rusqlite::Connection;
use serde_json::{Value, json};

fn quotes(db: &Connection, key: &str) -> Result<Vec<Value>> {
    rows(db,"SELECT e.id,e.entry,e.role,e.occurred,r.start,r.end,
        substr(e.body,r.start+1,min(360,r.end-r.start)) AS quote,(r.end-r.start)>360 AS clipped
        FROM refs r JOIN evidence e ON e.id=r.evidence WHERE r.memory=? AND e.privacy=0 AND e.hidden=0
        ORDER BY e.occurred,r.start",[key])
}

fn activity(scope: &Scope<'_>) -> Result<Vec<Value>> {
    let today = DateTime::parse_from_rfc3339(scope.at)
        .map_err(|_| "invalid_timestamp")?
        .with_timezone(&Local)
        .date_naive();
    let first = today - Duration::days(6);
    let start = midnight(first)?.to_rfc3339_opts(SecondsFormat::Micros, false);
    let counts = rows(
        scope.db,
        &format!(
            "SELECT date(substr(e.recorded,1,19),'localtime') AS day,count(*) AS count
        FROM evidence e WHERE {DIALOGUE} AND e.recorded BETWEEN ?2 AND ?3 GROUP BY 1"
        ),
        (0, start, scope.at),
    )?;
    let mut result = Vec::new();
    for i in 0..7 {
        let day = (first + Duration::days(i)).to_string();
        let count = counts
            .iter()
            .find(|v| v["day"] == day)
            .and_then(|v| v["count"].as_i64())
            .unwrap_or(0);
        result.push(json!({"day":day,"count":count}));
    }
    Ok(result)
}

fn reviews(scope: &Scope<'_>) -> Result<Vec<Value>> {
    let db = scope.db;
    let mut stmt = db.prepare(
        "SELECT m.*,t.topic FROM memories m JOIN memory_topics t ON t.memory=m.id
        WHERE m.state='active' AND m.privacy=0 AND (
            EXISTS(SELECT 1 FROM memory_basis b WHERE b.memory=m.id)
            OR (m.kind='episode' AND m.slot GLOB 'note.*' AND EXISTS (
                SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence WHERE r.memory=m.id
                AND e.entry='@notes' AND m.slot='note.'||e.id)))
        ORDER BY m.decided DESC,m.seq DESC LIMIT 60",
    )?;
    let mut items = Vec::new();
    for row in stmt.query_map([], Record::from_row)? {
        let row = row?;
        if !scope.visible(&row, false)? {
            continue;
        }
        let sources = quotes(db, &row.id)?;
        let manual = sources
            .iter()
            .any(|r| r["entry"] == "@notes" && row.slot.strip_prefix("note.") == r["id"].as_str());
        let mut item = json!({"id":row.id,"kind":row.kind,"text":row.body,"created":row.known,
            "decided":row.decided,"confirmed":row.approval.is_some(),"state":scope.classify(&row)?,"sources":sources});
        if manual {
            item["manual"] = json!(true);
        }
        items.push(item);
        if items.len() == 10 {
            break;
        }
    }
    Ok(items)
}

fn previews(scope: &Scope<'_>) -> Result<Vec<Value>> {
    let sql = format!(
        "{}, recent_facts AS (
        SELECT slot FROM memories WHERE kind='fact' AND state='active' AND privacy=0
        GROUP BY slot ORDER BY max(seq) DESC LIMIT 40),
        samples AS (SELECT *,row_number() OVER(PARTITION BY kind ORDER BY seq DESC) AS pos
            FROM visible WHERE kind<>'fact' OR slot IN (SELECT slot FROM recent_facts))
        SELECT * FROM samples WHERE pos<=40 ORDER BY seq DESC",
        projection(scope.db)?
    );
    let mut stmt = scope.db.prepare(&sql)?;
    let mut items = Vec::new();
    for row in stmt.query_map((0, scope.at, None::<&str>), Record::from_row)? {
        let row = row?;
        items.push(json!({"id":row.id,"kind":row.kind,"text":row.body,
            "decided":row.decided,"sources":quotes(scope.db,&row.id)?}));
    }
    Ok(items)
}

fn snapshot(scope: &Scope<'_>, include_previews: bool) -> Result<Value> {
    let db = scope.db;
    let mut entries = rows(
        db,
        &format!(
            "SELECT entry,sum(messages) AS count,count(*) AS sessions,
      max(last_at) AS last_at,count(*) OVER() AS total FROM (
        SELECT e.entry,count(*) AS messages,max(e.recorded) AS last_at
        FROM evidence e WHERE {DIALOGUE} GROUP BY e.entry,e.session,e.branch)
      GROUP BY entry ORDER BY last_at DESC,entry LIMIT 6"
        ),
        [0],
    )?;
    let total = entries
        .first()
        .and_then(|v| v["total"].as_i64())
        .unwrap_or(0);
    for entry in &mut entries {
        entry.as_object_mut().unwrap().remove("total");
    }
    let pending = query(
        scope,
        &json!({"resource":"memories","state":"pending","limit":1}),
    )?;
    let distribution = query(scope, &json!({"resource":"distribution"}))?;
    let mut result = json!({"activity":activity(scope)?,"reviews":reviews(scope)?,"entries":entries,
        "entry_total":total,"distribution":distribution,"pending_total":pending["total"]});
    if include_previews {
        result["memories"] = json!(previews(scope)?);
        result["evidence"] = json!(rows(
            db,
            &format!(
                "SELECT e.entry,e.role,e.occurred,substr(e.body,1,600) AS text,
            length(e.body)>600 AS clipped FROM evidence e WHERE {DIALOGUE}
            ORDER BY e.recorded DESC,e.rowid DESC LIMIT 30"
            ),
            [0]
        )?);
    } else {
        // An expiry during projection must not mark the old page as current.
        result["checkpoint"] = json!(checkpoint_at(db, scope.ceiling, Some(scope.at))?);
    }
    Ok(result)
}

pub fn dashboard_in(db: &Connection, section: &str, data: &Value, jobs: bool) -> Result<Value> {
    match section {
        "query" => browse(db, 0, data, jobs),
        "overview" | "snapshot" => {
            args::fields(data, &[], &[])?;
            // Pin the WAL view before taking the receipt cutoff.
            db.query_row("SELECT 1 FROM ledger", [], |_| Ok(()))?;
            let at = now();
            snapshot(&Scope::new(db, &at, 0, None), section == "snapshot")
        }
        _ => Err("invalid_arguments".into()),
    }
}

pub fn dashboard(ledger: &Ledger, section: &str, data: &Value, jobs: bool) -> Result<Value> {
    ledger.read(|db| dashboard_in(db, section, data, jobs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_checkpoint_crosses_expiry_with_its_projection() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ledger = Ledger::create(dir.path().join("book"))?;
        let note = crate::owner(&ledger, "note", &json!({"text":"合成时间边界样例"}))?;
        let before = "2099-01-07T11:59:59.999999+00:00";
        let expiry = "2099-01-07T12:00:00.000000+00:00";
        ledger.write(|db| {
            db.execute(
                "UPDATE memories SET expires=? WHERE id=?",
                (expiry, note["memory"].as_str().unwrap()),
            )?;
            Ok(())
        })?;
        ledger.read(|db| {
            let current = snapshot(&Scope::new(db, before, 0, None), false)?;
            let expired = snapshot(&Scope::new(db, expiry, 0, None), false)?;
            assert_eq!(current["reviews"][0]["state"], "current");
            assert_eq!(expired["reviews"][0]["state"], "historical");
            assert_ne!(current["checkpoint"], expired["checkpoint"]);
            Ok(())
        })
    }
}
