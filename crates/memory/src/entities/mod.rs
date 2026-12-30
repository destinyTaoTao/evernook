//! SQLite-native bi-temporal entity & association graph.
//! All rows in `entities`, `entity_aliases`, `entity_mentions`, `entity_edges`,
//! and `memory_links` are derived, rebuildable, privacy-partitioned (`0 | 1`,
//! never `Secret`), and bound to `memories(id)` with `ON DELETE CASCADE`.
pub(crate) mod extractor;
pub(crate) mod graph_lane;
pub(crate) mod query;

use crate::record::{Record, by_id};
use evernook_storage::{Ledger, Result};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};

pub use query::{entity, entity_timeline};

const MAX_ENTITY_PEERS: usize = 4;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExtractedEntity {
    pub canonical: String,
    pub surface: String,
    pub kind: String,
    pub start: usize,
    pub end: usize,
    pub aliases: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExtractedEdge {
    pub src_canonical: String,
    pub src_kind: String,
    pub predicate: String,
    pub dst_canonical: String,
    pub dst_kind: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Extraction {
    pub entities: Vec<ExtractedEntity>,
    pub edges: Vec<ExtractedEdge>,
}

/// Optional model-backed entity/relation extractor hook.
/// Defaults to [`NoopEntityExtractor`] so deterministic extraction runs with
/// zero model dependency; model providers can wire richer extraction later.
pub trait EntityExtractor {
    fn extract(&self, body: &str, kind: &str, slot: &str) -> Result<Extraction>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NoopEntityExtractor;

impl EntityExtractor for NoopEntityExtractor {
    fn extract(&self, _body: &str, _kind: &str, _slot: &str) -> Result<Extraction> {
        Ok(Extraction::default())
    }
}

/// Deterministic privacy-partitioned entity identifier (`ent:<24 hex>`).
/// Normal (`privacy = 0`) and Private (`privacy = 1`) partitions never share IDs.
pub(crate) fn entity_id(privacy: i64, kind: &str, canonical: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(privacy.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let hex = format!("{digest:x}");
    format!("ent:{}", &hex[..24])
}

fn entity_link_weight(kind: &str) -> f64 {
    match kind {
        "code" | "handle" | "quoted" => 0.75,
        "proper" => 0.65,
        _ => 0.55,
    }
}

fn normalize_text(raw: &str) -> String {
    evernook_storage::lexical::normalize(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn merge_extractions(mut base: Extraction, extra: Extraction) -> Extraction {
    let mut seen_ent: HashSet<(String, String, usize, usize)> = base
        .entities
        .iter()
        .map(|e| (e.canonical.clone(), e.kind.clone(), e.start, e.end))
        .collect();
    for mut ent in extra.entities {
        ent.canonical = normalize_text(&ent.canonical);
        if ent.canonical.is_empty() || ent.kind.is_empty() {
            continue;
        }
        let key = (ent.canonical.clone(), ent.kind.clone(), ent.start, ent.end);
        if seen_ent.insert(key) {
            base.entities.push(ent);
        }
    }
    let mut seen_edge: HashSet<(String, String, String)> = base
        .edges
        .iter()
        .map(|e| {
            (
                e.src_canonical.clone(),
                e.predicate.clone(),
                e.dst_canonical.clone(),
            )
        })
        .collect();
    for mut edge in extra.edges {
        edge.src_canonical = normalize_text(&edge.src_canonical);
        edge.dst_canonical = normalize_text(&edge.dst_canonical);
        edge.predicate = normalize_text(&edge.predicate);
        if edge.src_canonical.is_empty()
            || edge.dst_canonical.is_empty()
            || edge.predicate.is_empty()
            || edge.src_canonical == edge.dst_canonical
        {
            continue;
        }
        let key = (
            edge.src_canonical.clone(),
            edge.predicate.clone(),
            edge.dst_canonical.clone(),
        );
        if seen_edge.insert(key) {
            base.edges.push(edge);
        }
    }
    base
}

fn index_record(
    db: &Connection,
    row: &Record,
    extractor: &dyn EntityExtractor,
    mut recent_by_entity: Option<&mut HashMap<String, VecDeque<String>>>,
) -> Result<()> {
    // Secret (privacy >= 2) and non-active rows never enter the derived graph.
    if row.state != "active" || !(0..=1).contains(&row.privacy) {
        return Ok(());
    }

    // If a fact change or retraction supersedes a prior version, record
    // bi-temporal `invalid_at` on the prior version's derived edges.
    if row.kind == "fact"
        && matches!(row.action.as_str(), "change" | "retract" | "correct")
        && let Some(target) = &row.target
    {
        db.prepare_cached(
            "UPDATE entity_edges SET invalid_at=?1
             WHERE memory=?2 AND (invalid_at IS NULL OR invalid_at>?1)",
        )?
        .execute((&row.valid, target))?;
    }

    // Link structural relationships (revisions, action_facts, dream_merges).
    let mut insert_link = db.prepare_cached(
        "INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
         VALUES (?1,?2,?3,?4,?5)",
    )?;
    if let Some(prior) = row.target.as_deref().or(row.base.as_deref())
        && prior != row.id
        && let Some(prior_row) = by_id(db, prior)?
        && prior_row.privacy == row.privacy
    {
        insert_link.execute(params![&row.id, prior, "revises", 0.9f64, "structural"])?;
        insert_link.execute(params![prior, &row.id, "revises", 0.9f64, "structural"])?;
    }
    {
        let mut dep_stmt = db.prepare_cached(
            "SELECT d.fact FROM action_facts d JOIN memories f ON f.id=d.fact
             WHERE d.item=?1 AND f.privacy=?2
             UNION
             SELECT d.item FROM action_facts d JOIN memories a ON a.id=d.item
             WHERE d.fact=?1 AND a.privacy=?2",
        )?;
        let peers: Vec<String> = dep_stmt
            .query_map(params![&row.id, row.privacy], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for peer in peers {
            if peer != row.id {
                insert_link.execute(params![
                    &row.id,
                    &peer,
                    "depends_on",
                    0.85f64,
                    "structural"
                ])?;
                insert_link.execute(params![
                    &peer,
                    &row.id,
                    "depends_on",
                    0.85f64,
                    "structural"
                ])?;
            }
        }
    }
    {
        let mut merge_stmt = db.prepare_cached(
            "SELECT m.parent FROM dream_merges m JOIN memories p ON p.id=m.parent
             WHERE m.derived=?1 AND p.privacy=?2",
        )?;
        let parents: Vec<String> = merge_stmt
            .query_map(params![&row.id, row.privacy], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for parent in parents {
            if parent != row.id {
                insert_link.execute(params![
                    &row.id,
                    &parent,
                    "merged_from",
                    0.8f64,
                    "structural"
                ])?;
                insert_link.execute(params![
                    &parent,
                    &row.id,
                    "merged_from",
                    0.8f64,
                    "structural"
                ])?;
            }
        }
    }

    // Do not emit positive entity mentions/edges for retracted/disputed/closed bodies.
    if row.body.is_empty() || matches!(row.action.as_str(), "retract" | "dispute" | "close") {
        return Ok(());
    }

    let det = extractor::extract_deterministic(&row.body);
    let extra = extractor.extract(&row.body, &row.kind, &row.slot)?;
    let extraction = merge_extractions(det, extra);

    let mut insert_entity = db.prepare_cached(
        "INSERT OR IGNORE INTO entities(id,canonical,kind,privacy) VALUES (?1,?2,?3,?4)",
    )?;
    let mut insert_alias = db.prepare_cached(
        "INSERT OR IGNORE INTO entity_aliases(entity,alias,memory) VALUES (?1,?2,?3)",
    )?;
    let mut insert_mention = db.prepare_cached(
        "INSERT OR IGNORE INTO entity_mentions(entity,memory,start,end) VALUES (?1,?2,?3,?4)",
    )?;
    let mut insert_edge = db.prepare_cached(
        "INSERT OR IGNORE INTO entity_edges(src,predicate,dst,memory,valid_from,invalid_at,known_at,privacy)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
    )?;
    let mut peer_stmt = db.prepare_cached(
        "SELECT m.id FROM (
            SELECT DISTINCT memory FROM entity_mentions
            WHERE entity=?1 AND memory<>?2 LIMIT 32
         ) em JOIN memories m ON m.id=em.memory
         WHERE m.state='active' AND m.privacy=?3
         ORDER BY m.seq DESC LIMIT ?4",
    )?;

    let mut entity_ids: HashMap<(String, String), String> = HashMap::new();
    let mut distinct_entities: Vec<(String, String)> = Vec::new();
    let mut seen_ent_ids: HashSet<String> = HashSet::new();

    for ent in &extraction.entities {
        let eid = entity_id(row.privacy, &ent.kind, &ent.canonical);
        insert_entity.execute(params![&eid, &ent.canonical, &ent.kind, row.privacy])?;
        insert_mention.execute(params![&eid, &row.id, ent.start as i64, ent.end as i64])?;
        for alias in &ent.aliases {
            if !alias.is_empty() {
                insert_alias.execute(params![&eid, alias, &row.id])?;
            }
        }
        entity_ids.insert((ent.canonical.clone(), ent.kind.clone()), eid.clone());
        if seen_ent_ids.insert(eid.clone()) {
            distinct_entities.push((eid, ent.kind.clone()));
        }
    }

    let known_at = row.decided.as_deref().unwrap_or(&row.known);
    for edge in &extraction.edges {
        let src_id = entity_ids
            .entry((edge.src_canonical.clone(), edge.src_kind.clone()))
            .or_insert_with(|| entity_id(row.privacy, &edge.src_kind, &edge.src_canonical))
            .clone();
        insert_entity.execute(params![
            &src_id,
            &edge.src_canonical,
            &edge.src_kind,
            row.privacy
        ])?;
        let dst_id = entity_ids
            .entry((edge.dst_canonical.clone(), edge.dst_kind.clone()))
            .or_insert_with(|| entity_id(row.privacy, &edge.dst_kind, &edge.dst_canonical))
            .clone();
        insert_entity.execute(params![
            &dst_id,
            &edge.dst_canonical,
            &edge.dst_kind,
            row.privacy
        ])?;
        if src_id == dst_id {
            continue;
        }
        insert_edge.execute(params![
            &src_id,
            &edge.predicate,
            &dst_id,
            &row.id,
            &row.valid,
            &row.expires,
            known_at,
            row.privacy,
        ])?;
    }

    for (eid, kind) in distinct_entities {
        let weight = entity_link_weight(&kind);
        let origin = format!("entity:{eid}");
        if let Some(cache) = recent_by_entity.as_deref_mut() {
            let ring = cache.entry(eid).or_default();
            for peer in ring.iter() {
                if peer != &row.id {
                    insert_link.execute(params![
                        &row.id,
                        peer,
                        "shared_entity",
                        weight,
                        &origin
                    ])?;
                    insert_link.execute(params![
                        peer,
                        &row.id,
                        "shared_entity",
                        weight,
                        &origin
                    ])?;
                }
            }
            if ring.len() >= MAX_ENTITY_PEERS {
                ring.pop_front();
            }
            ring.push_back(row.id.clone());
        } else {
            let peers: Vec<String> = peer_stmt
                .query_map(
                    params![&eid, &row.id, row.privacy, MAX_ENTITY_PEERS as i64],
                    |r| r.get(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for peer in peers {
                insert_link.execute(params![&row.id, &peer, "shared_entity", weight, &origin])?;
                insert_link.execute(params![&peer, &row.id, "shared_entity", weight, &origin])?;
            }
        }
    }

    Ok(())
}

/// Populate derived entity & link rows for a newly published/confirmed memory.
pub(crate) fn index_memory(db: &Connection, memory_id: &str) -> Result<()> {
    index_memory_with(db, memory_id, &NoopEntityExtractor)
}

pub(crate) fn index_memory_with(
    db: &Connection,
    memory_id: &str,
    extractor: &dyn EntityExtractor,
) -> Result<()> {
    let Some(row) = by_id(db, memory_id)? else {
        return Ok(());
    };
    index_record(db, &row, extractor, None)
}

/// Deterministically clear and rebuild all entity/association tables from
/// authoritative `memories` rows (`privacy IN (0, 1)`).
pub(crate) fn rebuild_graph_in(db: &Connection, extractor: &dyn EntityExtractor) -> Result<Value> {
    db.execute_batch(
        "DELETE FROM memory_links;
         DELETE FROM entity_edges;
         DELETE FROM entity_mentions;
         DELETE FROM entity_aliases;
         DELETE FROM entities;",
    )?;

    let records: Vec<Record> = {
        let mut stmt = db.prepare(
            "SELECT m.*,t.topic FROM memories m JOIN memory_topics t ON t.memory=m.id
             WHERE m.state='active' AND m.privacy IN (0, 1)
             ORDER BY m.seq ASC",
        )?;
        stmt.query_map([], Record::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut recent_by_entity: HashMap<String, VecDeque<String>> = HashMap::new();
    for row in &records {
        index_record(db, row, extractor, Some(&mut recent_by_entity))?;
    }

    let (entities, mentions, edges, links): (i64, i64, i64, i64) = db.query_row(
        "SELECT
            (SELECT count(*) FROM entities),
            (SELECT count(*) FROM entity_mentions),
            (SELECT count(*) FROM entity_edges),
            (SELECT count(*) FROM memory_links)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    Ok(json!({
        "memories": records.len(),
        "entities": entities,
        "mentions": mentions,
        "edges": edges,
        "links": links,
    }))
}

/// Rebuild the derived entity & association graph using the default deterministic extractor.
pub fn rebuild_graph(ledger: &Ledger) -> Result<Value> {
    rebuild_graph_with(ledger, &NoopEntityExtractor)
}

/// Rebuild the derived entity & association graph with a custom [`EntityExtractor`] hook.
pub fn rebuild_graph_with(ledger: &Ledger, extractor: &dyn EntityExtractor) -> Result<Value> {
    ledger.write(|db| rebuild_graph_in(db, extractor))
}
