//! Navigation shares the same authorized snapshot and projection as retrieval.
use crate::{
    arguments as args,
    packet::{Access, Packet, add_quotes},
    pipeline::VectorHit,
    projection::{cached_topic_index, projection, projection_as_of},
    record::{Record, exists, items, rows},
    redact_for_egress,
    visibility::Scope,
};
use evernook_storage::{Result, now};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashSet;

pub(crate) fn index(scope: &Scope<'_>, preview: bool, egress: bool) -> Result<Vec<Value>> {
    cached_topic_index(scope, preview, egress, || {
        let columns = if preview {
            ", latest AS (
          SELECT topic,id,decided,count(*) OVER (PARTITION BY topic) AS count,
                 row_number() OVER (PARTITION BY topic ORDER BY decided DESC,seq DESC) AS pos FROM visible)
          SELECT l.topic,l.count,l.decided AS updated_at,m.body FROM latest l JOIN memories m ON m.id=l.id
          WHERE l.pos=1 ORDER BY l.decided DESC,l.topic"
        } else {
            "SELECT topic,count(*) AS count,max(decided) AS updated_at
         FROM visible GROUP BY topic ORDER BY updated_at DESC,topic"
        };
        let mut entries = if scope.fact_valid_at == scope.at {
            rows(
                scope.db,
                &format!("{}{columns}", projection(scope.db)?),
                (scope.ceiling, scope.at, scope.exclude),
            )?
        } else {
            rows(
                scope.db,
                &format!("{}{columns}", projection_as_of(scope.db)?),
                (scope.ceiling, scope.at, scope.exclude, scope.fact_valid_at),
            )?
        };
        if preview {
            for entry in &mut entries {
                let body = entry.as_object_mut().unwrap().remove("body").unwrap();
                let body = body.as_str().unwrap_or_default();
                let text = if egress {
                    redact_for_egress(body).unwrap_or_default()
                } else {
                    body.to_owned()
                };
                entry["overview"] = json!(
                    text.split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(72)
                        .collect::<String>()
                );
            }
        }
        Ok(entries)
    })
}

pub(crate) fn map(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(data, &[], &["budget", "egress"])?;
    let access = Access::read(db, token, data, 4096)?;
    let at = now();
    let scope = Scope::new(db, &at, access.tier, None);
    let mut packet = Packet::new(
        json!({"topic_index":[],"truncated":false}),
        &["topic_index"],
    );
    for entry in index(&scope, true, access.egress)? {
        if !packet.try_push_raw("topic_index", entry, access.budget) {
            packet.set_truncated(true);
            break;
        }
    }
    Ok(packet.into_value())
}

pub(crate) fn latest(scope: &Scope<'_>, topic: &str, limit: i64) -> Result<Vec<Record>> {
    if scope.fact_valid_at == scope.at {
        let sql = format!(
            "{} SELECT * FROM visible WHERE topic=?4 ORDER BY decided DESC,seq DESC LIMIT ?5",
            projection(scope.db)?
        );
        return Ok(scope
            .db
            .prepare_cached(&sql)?
            .query_map(
                (scope.ceiling, scope.at, scope.exclude, topic, limit),
                Record::from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?);
    }
    let sql = format!(
        "{} SELECT * FROM visible WHERE topic=?5 ORDER BY decided DESC,seq DESC LIMIT ?6",
        projection_as_of(scope.db)?
    );
    Ok(scope
        .db
        .prepare_cached(&sql)?
        .query_map(
            (
                scope.ceiling,
                scope.at,
                scope.exclude,
                scope.fact_valid_at,
                topic,
                limit,
            ),
            Record::from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn read(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(data, &["topic"], &["budget", "egress", "memory_id"])?;
    let topic = data["topic"].as_str().ok_or("invalid_topic")?;
    args::topic(topic)?;
    let access = Access::read(db, token, data, 8192)?;
    let at = now();
    let scope = Scope::new(db, &at, access.tier, None);
    if !data["memory_id"].is_null() {
        let id = args::key(data, "memory_id")?;
        let mut packet = Packet::new(
            json!({"topic":topic,"items":[],"quotes":[],"truncated":false}),
            &["items", "quotes"],
        );
        let sql = format!(
            "{} SELECT 1 FROM visible WHERE topic=?4 AND id=?5",
            projection(db)?
        );
        if exists(db, &sql, (access.tier, &at, None::<&str>, topic, id))? {
            add_quotes(db, &mut packet, id, access, 1)?;
        }
        Ok(packet.into_value())
    } else {
        let records = latest(&scope, topic, 51)?;
        let mut packet = Packet::new(
            json!({"topic":topic,"items":[],"truncated":records.len() > 50}),
            &["items"],
        );
        let limit = records.len().min(50);
        for item in items(db, &records[..limit])? {
            packet.add(
                "items",
                item,
                access.budget,
                access.budget,
                access.egress,
                1,
            );
        }
        Ok(packet.into_value())
    }
}

/// Rank inside a topic before applying the 48-row context cap. Lexical,
/// quoted-source and vector hits form independent lists with shared visibility.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ranked(
    scope: &Scope<'_>,
    topic: &str,
    query: &str,
    expression: &str,
    codes: &crate::codes::Codes,
    deep: bool,
    vectors: &[VectorHit],
    similarity_floor: Option<f32>,
) -> Result<Vec<Record>> {
    let floor = similarity_floor.unwrap_or(0.0);
    let mut seen = HashSet::new();
    let filtered_vectors: Vec<&str> = vectors
        .iter()
        .filter(|h| h.similarity.is_finite() && h.similarity >= floor)
        .filter(|h| seen.insert(h.id.as_str()))
        .take(24)
        .map(|h| h.id.as_str())
        .collect();
    if expression.is_empty() && filtered_vectors.is_empty() {
        return if query.trim().is_empty() {
            latest(scope, topic, 49)
        } else {
            Ok(Vec::new())
        };
    }
    let db = scope.db;
    let as_of_mode = scope.fact_valid_at != scope.at;
    let (prefix, valid_param, topic_p, expr_p, vec_p, query_p) = if as_of_mode {
        (projection_as_of(db)?, "?4", "?5", "?6", "?7", "?8")
    } else {
        (projection(db)?, "?2", "?4", "?5", "?6", "?7")
    };
    let mut sql = format!(
        "{prefix},scoped AS MATERIALIZED
        (SELECT id,kind,slot,seq,topic FROM visible WHERE topic={topic_p})"
    );
    let mut hits = Vec::new();
    let mut priority = String::new();
    if !expression.is_empty() {
        sql.push_str(&format!(
            ",lexical AS MATERIALIZED (SELECT rowid AS seq,rank FROM memory_search WHERE memory_search MATCH {expr_p})"
        ));
        hits.push(
            "SELECT s.id,row_number() OVER(ORDER BY f.rank,s.seq DESC)
             FROM lexical f JOIN scoped s ON s.seq=f.seq"
                .to_owned(),
        );
        let alias = crate::search::alias_filter_with(valid_param);
        hits.push(format!(
            "SELECT s.id,row_number() OVER(ORDER BY f.rank,s.seq DESC)
            FROM lexical f CROSS JOIN memories m ON m.seq=f.seq
            CROSS JOIN scoped s ON s.kind='fact' AND s.slot=m.slot AND s.id<>m.id
            JOIN memory_topics t ON t.memory=m.id AND t.topic=s.topic WHERE {alias}"
        ));
        if !codes.all.is_empty() {
            priority=format!("CASE WHEN code_match(m.body) THEN 2 WHEN s.kind='fact' AND EXISTS (
                SELECT 1 FROM memories m JOIN memory_topics t ON t.memory=m.id AND t.topic=s.topic
                WHERE m.slot=s.slot AND m.seq<s.seq AND {alias} AND (m.expires IS NULL OR m.expires>{valid_param})
                AND code_match(m.body) AND NOT EXISTS (
                    SELECT 1 FROM memories x WHERE x.kind='fact' AND x.slot=s.slot AND x.state='active'
                    AND x.seq>m.seq AND x.seq<s.seq AND x.action='retract' AND x.valid<={valid_param} AND x.decided<=?2))
                THEN 1 ELSE 0 END DESC,");
        }
        if deep {
            hits.push(format!(
                "SELECT s.id,row_number() OVER(ORDER BY f.rank,s.seq DESC)
                FROM original_search f JOIN evidence e ON e.rowid=f.rowid
                JOIN refs r ON r.evidence=e.id JOIN scoped s ON s.id=r.memory
                WHERE original_search MATCH {expr_p}"
            ));
        }
    }
    // Bind vectors as data. The final join excludes foreign and obsolete IDs.
    hits.push(format!("SELECT value,key+1 FROM json_each({vec_p})"));
    let hits = hits.join(" UNION ALL ");
    sql.push_str(&format!(",hits(id,pos) AS ({hits}),topic_rank AS (
            SELECT id,min(pos) AS best FROM hits GROUP BY id)
        SELECT m.*,s.topic FROM topic_rank r JOIN scoped s ON s.id=r.id JOIN memories m ON m.id=s.id
        ORDER BY {priority}(instr(lower(m.body),lower({query_p}))>0) DESC,r.best,m.decided DESC,m.seq DESC LIMIT 49"));
    let selected = serde_json::to_string(&filtered_vectors)?;
    if as_of_mode {
        return Ok(db
            .prepare_cached(&sql)?
            .query_map(
                (
                    scope.ceiling,
                    scope.at,
                    scope.exclude,
                    scope.fact_valid_at,
                    topic,
                    expression,
                    selected,
                    query,
                ),
                Record::from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?);
    }
    Ok(db
        .prepare_cached(&sql)?
        .query_map(
            (
                scope.ceiling,
                scope.at,
                scope.exclude,
                topic,
                expression,
                selected,
                query,
            ),
            Record::from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}
