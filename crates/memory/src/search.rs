//! Resolve lexical aliases and semantic neighbors to eligible, effective IDs.
//! A correction may still be found by its former wording. An old vector alone
//! must never surface that wording as a current answer.
use crate::{
    codes::Codes,
    projection::projection,
    record::{Record, by_id, exists},
    visibility::{SOURCE_VISIBLE, Scope},
};
use evernook_storage::Result;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

pub(crate) fn alias_filter() -> String {
    format!(
        "m.kind='fact' AND m.state='active' AND m.valid<=?2 AND m.decided<=?2
       AND m.action NOT IN ('dispute','retract')
       AND m.seq>coalesce((SELECT max(cutoff) FROM fact_blocks WHERE slot=m.slot
           AND valid<=?2 AND known<=?2),0)
       AND ({SOURCE_VISIBLE})
       AND (?3 IS NULL OR (m.approval IS NOT ?3 AND NOT EXISTS (
           SELECT 1 FROM refs WHERE memory=m.id AND evidence=?3
           UNION ALL SELECT 1 FROM memory_basis WHERE memory=m.id AND evidence=?3)))"
    )
}

pub(crate) fn recent(scope: &Scope<'_>) -> Result<HashMap<String, Vec<Record>>> {
    let sql=format!("{},
        recent AS (SELECT *,row_number() OVER(PARTITION BY kind ORDER BY seq DESC) AS pos FROM visible
           WHERE kind IN ('soul','user','active','care'))
        SELECT * FROM recent WHERE pos<=40 ORDER BY seq DESC",projection(scope.db)?);
    let mut groups: HashMap<String, Vec<Record>> = HashMap::new();
    let mut stmt = scope.db.prepare_cached(&sql)?;
    for result in stmt.query_map((scope.ceiling, scope.at, scope.exclude), Record::from_row)? {
        let row = result?;
        groups.entry(row.kind.clone()).or_default().push(row);
    }
    Ok(groups)
}

pub(crate) fn profiles(scope: &Scope<'_>, expression: &str) -> Result<Vec<Record>> {
    if expression.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "{} SELECT m.* FROM memory_search s CROSS JOIN visible m ON m.id=s.id
        WHERE memory_search MATCH ?4 AND m.kind='user' ORDER BY rank,m.seq DESC LIMIT 32",
        projection(scope.db)?
    );
    Ok(scope
        .db
        .prepare_cached(&sql)?
        .query_map(
            (scope.ceiling, scope.at, scope.exclude, expression),
            Record::from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

#[derive(Default)]
pub(crate) struct Hits {
    pub records: Vec<Record>,
    pub priority: usize,
    pub blocked_echoes: HashSet<String>,
}

pub(crate) fn lexical(scope: &Scope<'_>, expression: &str, codes: &Codes) -> Result<Hits> {
    if expression.is_empty() {
        return Ok(Hits::default());
    }
    let selection = format!(
        "FROM memory_search s CROSS JOIN memories m ON m.id=s.id
          WHERE memory_search MATCH ?4 AND m.state='active' AND m.privacy<=?1
          AND m.kind IN ('episode','fact','experience','insight') AND m.valid<=?2
          AND (m.kind<>'fact' OR ({}))",
        alias_filter()
    );
    let mut seen = HashSet::new();
    let mut result = Hits {
        blocked_echoes: codes.unindexed.clone(),
        ..Default::default()
    };
    if !codes.all.is_empty() {
        let sql = format!(
            "SELECT m.id,m.kind,m.slot,m.seq,m.expires,m.body {selection}
            AND code_match(m.body) ORDER BY rank,m.seq DESC"
        );
        let mut stmt = scope.db.prepare_cached(&sql)?;
        let mut cursor = stmt.query(params![
            scope.ceiling,
            scope.at,
            scope.exclude,
            codes.expression
        ])?;
        let mut aliases: Vec<Record> = Vec::new();
        while let Some(row) = cursor.next()? {
            let kind = row.get::<_, String>("kind")?;
            let slot = row.get::<_, String>("slot")?;
            let key = row.get::<_, String>("id")?;
            let head = scope.current(&kind, &slot)?;
            if kind == "fact"
                && head.as_ref().is_none_or(|r| r.id != key)
                && result.blocked_echoes != codes.all
            {
                // Never let an assistant reply revive obsolete or unverified codes.
                let old = codes.matched(&row.get::<_, String>("body")?, (0, usize::MAX));
                let live = head
                    .as_ref()
                    .map(|r| codes.matched(&r.body, (0, usize::MAX)))
                    .unwrap_or_default();
                result.blocked_echoes.extend(old.difference(&live).cloned());
            }
            let Some(head) = head else { continue };
            if seen.contains(&head.id) {
                continue;
            }
            if head.id != key {
                let seq = row.get::<_, i64>("seq")?;
                if kind == "fact"
                    && aliases.len() < 32
                    && seq < head.seq
                    && !aliases.iter().any(|r| r.id == head.id)
                    && row
                        .get::<_, Option<String>>("expires")?
                        .as_deref()
                        .is_none_or(|end| end > scope.at)
                    && !exists(
                        scope.db,
                        "SELECT 1 FROM memories WHERE kind='fact' AND slot=?1
                          AND state='active' AND seq>?2 AND seq<?3 AND action='retract'
                          AND valid<=?4 AND decided<=?4",
                        (&slot, seq, head.seq, scope.at),
                    )?
                {
                    aliases.push(head);
                }
                continue;
            }
            seen.insert(head.id.clone());
            result.records.push(head);
            if result.records.len() == 32 {
                result.priority = 32;
                result.blocked_echoes = codes.all.clone();
                return Ok(result);
            }
        }
        for head in aliases {
            if seen.insert(head.id.clone()) {
                result.records.push(head);
                if result.records.len() == 32 {
                    result.priority = 32;
                    return Ok(result);
                }
            }
        }
    }
    result.priority = result.records.len();
    let sql = format!("SELECT m.id,m.kind,m.slot {selection} ORDER BY rank,m.seq DESC");
    let mut stmt = scope.db.prepare_cached(&sql)?;
    let mut cursor = stmt.query(params![scope.ceiling, scope.at, scope.exclude, expression])?;
    while let Some(row) = cursor.next()? {
        let kind = row.get::<_, String>("kind")?;
        let slot = row.get::<_, String>("slot")?;
        let Some(head) = scope.current(&kind, &slot)? else {
            continue;
        };
        if (kind == "fact" || head.id == row.get::<_, String>("id")?)
            && seen.insert(head.id.clone())
        {
            result.records.push(head);
            if result.records.len() == 32 {
                break;
            }
        }
    }
    Ok(result)
}

pub(crate) fn fuse(
    scope: &Scope<'_>,
    lexical: &[Record],
    vector_ids: &[String],
) -> Result<Vec<Record>> {
    let mut found: HashMap<String, Record> =
        lexical.iter().map(|r| (r.id.clone(), r.clone())).collect();
    let mut order: Vec<String> = lexical.iter().map(|r| r.id.clone()).collect();
    let mut fused = Vec::new();
    for id in vector_ids.iter().take(24) {
        if fused.contains(id) {
            continue;
        }
        if !found.contains_key(id) {
            let Some(row) = by_id(scope.db, id)? else {
                continue;
            };
            if row.state != "active"
                || row.privacy > scope.ceiling
                || !matches!(
                    row.kind.as_str(),
                    "episode" | "fact" | "experience" | "insight"
                )
                || !scope
                    .current(&row.kind, &row.slot)?
                    .is_some_and(|head| head.id == *id)
            {
                continue;
            }
            found.insert(id.clone(), row);
            order.push(id.clone());
        }
        fused.push(id.clone());
    }
    for (i, id) in order.into_iter().enumerate() {
        if !fused.contains(&id) {
            fused.insert((2 * i).min(fused.len()), id);
        }
    }
    Ok(fused
        .iter()
        .take(48)
        .filter_map(|id| found.remove(id))
        .collect())
}
