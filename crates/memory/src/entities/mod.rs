//! SQLite-native bi-temporal entity & association graph.
//! All rows in `entities`, `entity_aliases`, `entity_mentions`, `entity_edges`,
//! and `memory_links` are derived, rebuildable, privacy-partitioned (`0 | 1`,
//! never `Secret`), and bound to `memories(id)` with `ON DELETE CASCADE`.
pub(crate) mod extractor;
pub(crate) mod graph_lane;
pub(crate) mod query;

use crate::{
    record::{Record, by_id, ids},
    visibility::Scope,
};
use evernook_storage::{Ledger, Result, now};
use rusqlite::{Connection, params, params_from_iter, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};

pub use query::{entity, entity_timeline};

const MAX_ENTITY_PEERS: usize = 4;
const BATCH_CHUNK: usize = 64;
const HEX: &[u8; 16] = b"0123456789abcdef";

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
/// zero model dependency. Model-backed hooks must recheck before retries.
///
/// Privacy invariant: [`extract_with_privacy`] is called with each memory's
/// `privacy` tier (`0` = Normal, `1` = Private; Secret never enters). The
/// default implementation fails closed for `privacy != 0` so a privacy-blind
/// extractor bound to a remote Normal route can never receive Private text.
pub trait EntityExtractor {
    fn extract(&self, body: &str, kind: &str, slot: &str) -> Result<Extraction>;

    fn extract_with_privacy(
        &self,
        body: &str,
        kind: &str,
        slot: &str,
        privacy: i64,
    ) -> Result<Extraction> {
        if privacy == 0 {
            self.extract(body, kind, slot)
        } else {
            Ok(Extraction::default())
        }
    }

    /// Called outside a transaction with an input-specific validity check.
    /// Implementations making multiple requests must use it before each send.
    fn extract_verified(
        &self,
        body: &str,
        kind: &str,
        slot: &str,
        privacy: i64,
        _verify: &dyn Fn() -> bool,
    ) -> Result<Extraction> {
        self.extract_with_privacy(body, kind, slot, privacy)
    }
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
    match privacy {
        0 => hasher.update(b"0"),
        1 => hasher.update(b"1"),
        other => hasher.update(other.to_string().as_bytes()),
    }
    hasher.update(b"\0");
    hasher.update(kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(28);
    out.push_str("ent:");
    for &b in &digest[..12] {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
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
    if extra.entities.is_empty() && extra.edges.is_empty() {
        return base;
    }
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

fn index_record(db: &Connection, row: &Record) -> Result<()> {
    // Secret (privacy >= 2) and non-active rows never enter the derived graph.
    if row.state != "active" || !(0..=1).contains(&row.privacy) {
        return Ok(());
    }

    // If a fact change or retraction supersedes a prior version within the same
    // privacy tier, record bi-temporal `invalid_at` on the prior version's derived
    // edges. Never stamp a Private fact's timestamp onto a Normal edge.
    if row.kind == "fact"
        && matches!(row.action.as_str(), "change" | "retract" | "correct")
        && let Some(target) = &row.target
    {
        db.prepare_cached(
            "UPDATE entity_edges SET invalid_at=?1
             WHERE memory=?2 AND privacy=?3 AND (invalid_at IS NULL OR invalid_at>?1)",
        )?
        .execute(params![&row.valid, target, row.privacy])?;
    }

    // Link structural relationships only when the record kind can participate.
    let mut structural: Vec<(String, &'static str, f64)> = Vec::new();
    if let Some(prior) = row.target.as_deref().or(row.base.as_deref())
        && prior != row.id
        && let Some(prior_row) = by_id(db, prior)?
        && prior_row.privacy == row.privacy
    {
        structural.push((prior.to_owned(), "revises", 0.9));
    }
    if matches!(row.kind.as_str(), "active" | "care" | "fact") {
        let mut dep_stmt = db.prepare_cached(
            "SELECT d.fact FROM action_facts d JOIN memories f ON f.id=d.fact
             WHERE d.item=?1 AND f.privacy=?2
             UNION
             SELECT d.item FROM action_facts d JOIN memories a ON a.id=d.item
             WHERE d.fact=?1 AND a.privacy=?2",
        )?;
        for peer in dep_stmt.query_map(params![&row.id, row.privacy], |r| r.get::<_, String>(0))? {
            let peer = peer?;
            if peer != row.id {
                structural.push((peer, "depends_on", 0.85));
            }
        }
    }
    if row.kind == "insight" {
        let mut merge_stmt = db.prepare_cached(
            "SELECT m.parent FROM dream_merges m JOIN memories p ON p.id=m.parent
             WHERE m.derived=?1 AND p.privacy=?2",
        )?;
        for parent in
            merge_stmt.query_map(params![&row.id, row.privacy], |r| r.get::<_, String>(0))?
        {
            let parent = parent?;
            if parent != row.id {
                structural.push((parent, "merged_from", 0.8));
            }
        }
    }
    if !structural.is_empty() {
        let mut insert_link = db.prepare_cached(
            "INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
             VALUES (?1,?2,?3,?4,?5)",
        )?;
        for (peer, relation, weight) in structural {
            insert_link.execute(params![&row.id, &peer, relation, weight, "structural"])?;
            insert_link.execute(params![&peer, &row.id, relation, weight, "structural"])?;
        }
    }

    // Do not emit positive entity mentions/edges for retracted/disputed/closed bodies.
    if row.body.is_empty() || matches!(row.action.as_str(), "retract" | "dispute" | "close") {
        return Ok(());
    }

    // Model callbacks are only run outside write transactions in rebuild_graph_with.
    let extraction = extractor::extract_deterministic(&row.body);
    if extraction.entities.is_empty() && extraction.edges.is_empty() {
        return Ok(());
    }

    let mut insert_entity = db.prepare_cached(
        "INSERT OR IGNORE INTO entities(id,canonical,kind,privacy) VALUES (?1,?2,?3,?4)",
    )?;
    let mut insert_mention = db.prepare_cached(
        "INSERT OR IGNORE INTO entity_mentions(entity,memory,start,end) VALUES (?1,?2,?3,?4)",
    )?;

    let mut entity_ids: HashMap<(String, String), String> =
        HashMap::with_capacity(extraction.entities.len());
    let mut distinct_entities: Vec<(String, String)> =
        Vec::with_capacity(extraction.entities.len());
    let mut seen_ent_ids: HashSet<String> = HashSet::with_capacity(extraction.entities.len());
    let mut has_aliases = false;

    for ent in &extraction.entities {
        let eid = entity_id(row.privacy, &ent.kind, &ent.canonical);
        if seen_ent_ids.insert(eid.clone()) {
            insert_entity.execute(params![&eid, &ent.canonical, &ent.kind, row.privacy])?;
            distinct_entities.push((eid.clone(), ent.kind.clone()));
        }
        insert_mention.execute(params![&eid, &row.id, ent.start as i64, ent.end as i64])?;
        if !ent.aliases.is_empty() {
            has_aliases = true;
        }
        entity_ids.insert((ent.canonical.clone(), ent.kind.clone()), eid);
    }

    if has_aliases {
        let mut insert_alias = db.prepare_cached(
            "INSERT OR IGNORE INTO entity_aliases(entity,alias,memory) VALUES (?1,?2,?3)",
        )?;
        for ent in &extraction.entities {
            if ent.aliases.is_empty() {
                continue;
            }
            if let Some(eid) = entity_ids.get(&(ent.canonical.clone(), ent.kind.clone())) {
                for alias in &ent.aliases {
                    if !alias.is_empty() {
                        insert_alias.execute(params![eid, alias, &row.id])?;
                    }
                }
            }
        }
    }

    if !extraction.edges.is_empty() {
        let mut insert_edge = db.prepare_cached(
            "INSERT OR IGNORE INTO entity_edges(src,predicate,dst,memory,valid_from,invalid_at,known_at,privacy)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        )?;
        let known_at = row.decided.as_deref().unwrap_or(&row.known);
        for edge in &extraction.edges {
            let src_id = entity_ids
                .entry((edge.src_canonical.clone(), edge.src_kind.clone()))
                .or_insert_with(|| entity_id(row.privacy, &edge.src_kind, &edge.src_canonical))
                .clone();
            if seen_ent_ids.insert(src_id.clone()) {
                insert_entity.execute(params![
                    &src_id,
                    &edge.src_canonical,
                    &edge.src_kind,
                    row.privacy
                ])?;
            }
            let dst_id = entity_ids
                .entry((edge.dst_canonical.clone(), edge.dst_kind.clone()))
                .or_insert_with(|| entity_id(row.privacy, &edge.dst_kind, &edge.dst_canonical))
                .clone();
            if seen_ent_ids.insert(dst_id.clone()) {
                insert_entity.execute(params![
                    &dst_id,
                    &edge.dst_canonical,
                    &edge.dst_kind,
                    row.privacy
                ])?;
            }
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
    }

    if !distinct_entities.is_empty() {
        // Match the rebuild ring's sequence order, including late confirmation
        // of an earlier draft. One memory can mention an entity several times.
        let mut neighbors = db.prepare_cached(
            "WITH peers AS (
                SELECT DISTINCT m.seq,m.id FROM entity_mentions em JOIN memories m ON m.id=em.memory
                WHERE em.entity=?1 AND m.state='active' AND m.privacy=?2
             ), earlier AS (SELECT * FROM peers WHERE seq<?3 ORDER BY seq DESC LIMIT ?4),
                later AS (SELECT * FROM peers WHERE seq>?3 ORDER BY seq ASC LIMIT ?4)
             SELECT id,seq FROM earlier UNION ALL SELECT id,seq FROM later ORDER BY seq",
        )?;
        let mut unlink = db.prepare_cached(
            "DELETE FROM memory_links WHERE relation='shared_entity' AND origin=?1
               AND ((src=?2 AND dst=?3) OR (src=?3 AND dst=?2))",
        )?;
        let mut insert_link = db.prepare_cached(
            "INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
             VALUES (?1,?2,?3,?4,?5)",
        )?;
        for (eid, kind) in distinct_entities {
            let weight = entity_link_weight(&kind);
            let peers = neighbors
                .query_map(
                    params![&eid, row.privacy, row.seq, MAX_ENTITY_PEERS as i64],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let origin = format!("entity:{eid}");
            // Pairs spanning the insertion at exactly the previous ring width
            // are now one step too far apart. Preserve other shared origins.
            for pair in peers.windows(MAX_ENTITY_PEERS + 1) {
                unlink.execute(params![&origin, pair[0].0, pair[MAX_ENTITY_PEERS].0])?;
            }
            for (peer, _) in peers {
                insert_link.execute(params![&row.id, &peer, "shared_entity", weight, &origin])?;
                insert_link.execute(params![&peer, &row.id, "shared_entity", weight, &origin])?;
            }
        }
    }

    Ok(())
}

/// Populate derived entity & link rows for a newly published/confirmed memory.
pub(crate) fn index_memory(db: &Connection, memory_id: &str) -> Result<()> {
    let Some(row) = by_id(db, memory_id)? else {
        return Ok(());
    };
    index_record(db, &row)
}

struct RebuildRow {
    id: String,
    kind: String,
    slot: String,
    body: String,
    action: String,
    privacy: i64,
    valid: String,
    known: String,
    decided: Option<String>,
    expires: Option<String>,
    target: Option<String>,
}

struct EntityPeerRing {
    origin: String,
    peers: VecDeque<String>,
}

fn multi_row_insert_sql(table: &str, cols: &str, row_tpl: &str, rows: usize) -> String {
    let mut sql = String::with_capacity(64 + rows * (row_tpl.len() + 3));
    sql.push_str("INSERT OR IGNORE INTO ");
    sql.push_str(table);
    sql.push('(');
    sql.push_str(cols);
    sql.push_str(") VALUES ");
    for r in 0..rows {
        if r > 0 {
            sql.push(',');
        }
        sql.push('(');
        sql.push_str(row_tpl);
        sql.push(')');
    }
    sql
}

fn flush_mentions(
    db: &Connection,
    batch_sql: &str,
    buf: &mut Vec<(String, String, i64, i64)>,
) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let mut idx = 0;
    if buf.len() >= BATCH_CHUNK {
        let mut batch_stmt = db.prepare_cached(batch_sql)?;
        let mut flat: Vec<ValueRef<'_>> = Vec::with_capacity(BATCH_CHUNK * 4);
        while idx + BATCH_CHUNK <= buf.len() {
            flat.clear();
            for (eid, mid, start, end) in &buf[idx..idx + BATCH_CHUNK] {
                flat.push(ValueRef::Text(eid.as_bytes()));
                flat.push(ValueRef::Text(mid.as_bytes()));
                flat.push(ValueRef::Integer(*start));
                flat.push(ValueRef::Integer(*end));
            }
            batch_stmt.execute(params_from_iter(flat.iter().copied()))?;
            idx += BATCH_CHUNK;
        }
    }
    if idx < buf.len() {
        let mut single = db.prepare_cached(
            "INSERT OR IGNORE INTO entity_mentions(entity,memory,start,end) VALUES (?1,?2,?3,?4)",
        )?;
        for (eid, mid, start, end) in &buf[idx..] {
            single.execute(params![eid, mid, start, end])?;
        }
    }
    buf.clear();
    Ok(())
}

fn flush_links(
    db: &Connection,
    batch_sql: &str,
    buf: &mut Vec<(String, String, f64, String)>,
) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let mut idx = 0;
    if buf.len() >= BATCH_CHUNK {
        let mut batch_stmt = db.prepare_cached(batch_sql)?;
        let mut flat: Vec<ValueRef<'_>> = Vec::with_capacity(BATCH_CHUNK * 4);
        while idx + BATCH_CHUNK <= buf.len() {
            flat.clear();
            for (src, dst, weight, origin) in &buf[idx..idx + BATCH_CHUNK] {
                flat.push(ValueRef::Text(src.as_bytes()));
                flat.push(ValueRef::Text(dst.as_bytes()));
                flat.push(ValueRef::Real(*weight));
                flat.push(ValueRef::Text(origin.as_bytes()));
            }
            batch_stmt.execute(params_from_iter(flat.iter().copied()))?;
            idx += BATCH_CHUNK;
        }
    }
    if idx < buf.len() {
        let mut single = db.prepare_cached(
            "INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
             VALUES (?1,?2,'shared_entity',?3,?4)",
        )?;
        for (src, dst, weight, origin) in &buf[idx..] {
            single.execute(params![src, dst, weight, origin])?;
        }
    }
    buf.clear();
    Ok(())
}

fn load_rebuild_rows(db: &Connection) -> Result<Vec<RebuildRow>> {
    let mut stmt = db.prepare_cached(
        "SELECT id,kind,slot,body,action,privacy,valid,known,decided,expires,target
         FROM memories
         WHERE state='active' AND privacy IN (0, 1)
         ORDER BY seq ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(RebuildRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                slot: r.get(2)?,
                body: r.get(3)?,
                action: r.get(4)?,
                privacy: r.get(5)?,
                valid: r.get(6)?,
                known: r.get(7)?,
                decided: r.get(8)?,
                expires: r.get(9)?,
                target: r.get(10)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Deterministically clear and rebuild all entity/association tables from
/// authoritative `memories` rows (`privacy IN (0, 1)`) in a single write
/// transaction with batched SQL statements and cached entity IDs.
/// External results must still describe the same currently visible input. Keep
/// local deterministic history available for authorized time-travel queries.
fn rebuild_graph_commit(
    db: &Connection,
    mut precomputed: HashMap<String, (Record, Extraction)>,
) -> Result<Value> {
    db.execute_batch(
        "DELETE FROM memory_links;
         DELETE FROM entity_edges;
         DELETE FROM entity_mentions;
         DELETE FROM entity_aliases;
         DELETE FROM entities;

         INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
         SELECT m.id, prior.id, 'revises', 0.9, 'structural'
         FROM memories m
         JOIN memories prior ON prior.id = coalesce(m.target, m.base)
         WHERE m.state='active' AND m.privacy IN (0, 1)
           AND prior.id <> m.id AND prior.privacy = m.privacy;

         INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
         SELECT prior.id, m.id, 'revises', 0.9, 'structural'
         FROM memories m
         JOIN memories prior ON prior.id = coalesce(m.target, m.base)
         WHERE m.state='active' AND m.privacy IN (0, 1)
           AND prior.id <> m.id AND prior.privacy = m.privacy;

         INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
         SELECT d.item, d.fact, 'depends_on', 0.85, 'structural'
         FROM action_facts d
         JOIN memories a ON a.id = d.item
         JOIN memories f ON f.id = d.fact
         WHERE a.state='active' AND f.state='active'
           AND a.privacy IN (0, 1) AND f.privacy = a.privacy AND d.item <> d.fact;

         INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
         SELECT d.fact, d.item, 'depends_on', 0.85, 'structural'
         FROM action_facts d
         JOIN memories a ON a.id = d.item
         JOIN memories f ON f.id = d.fact
         WHERE a.state='active' AND f.state='active'
           AND a.privacy IN (0, 1) AND f.privacy = a.privacy AND d.item <> d.fact;

         INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
         SELECT dm.derived, dm.parent, 'merged_from', 0.8, 'structural'
         FROM dream_merges dm
         JOIN memories d ON d.id = dm.derived
         JOIN memories p ON p.id = dm.parent
         WHERE d.state='active' AND d.privacy IN (0, 1)
           AND p.privacy = d.privacy AND dm.derived <> dm.parent;

         INSERT OR IGNORE INTO memory_links(src,dst,relation,weight,origin)
         SELECT dm.parent, dm.derived, 'merged_from', 0.8, 'structural'
         FROM dream_merges dm
         JOIN memories d ON d.id = dm.derived
         JOIN memories p ON p.id = dm.parent
         WHERE d.state='active' AND d.privacy IN (0, 1)
           AND p.privacy = d.privacy AND dm.derived <> dm.parent;",
    )?;

    let records = load_rebuild_rows(db)?;
    let at = now();

    let mention_batch_sql = multi_row_insert_sql(
        "entity_mentions",
        "entity,memory,start,end",
        "?,?,?,?",
        BATCH_CHUNK,
    );
    let link_batch_sql = multi_row_insert_sql(
        "memory_links",
        "src,dst,relation,weight,origin",
        "?,?,'shared_entity',?,?",
        BATCH_CHUNK,
    );

    let mut entity_id_cache: HashMap<(i64, String, String), String> = HashMap::new();
    let mut recent_by_entity: HashMap<String, EntityPeerRing> = HashMap::new();
    let mut pending_mentions: Vec<(String, String, i64, i64)> = Vec::with_capacity(BATCH_CHUNK * 2);
    let mut pending_links: Vec<(String, String, f64, String)> = Vec::with_capacity(BATCH_CHUNK * 4);
    let mut pending_invalidations: Vec<(String, String, i64)> = Vec::new();
    let mut distinct_entities: Vec<(String, String)> = Vec::new();
    let mut seen_ent_ids: HashSet<String> = HashSet::new();

    {
        let mut insert_entity = db.prepare_cached(
            "INSERT OR IGNORE INTO entities(id,canonical,kind,privacy) VALUES (?1,?2,?3,?4)",
        )?;
        let mut insert_alias = db.prepare_cached(
            "INSERT OR IGNORE INTO entity_aliases(entity,alias,memory) VALUES (?1,?2,?3)",
        )?;
        let mut insert_edge = db.prepare_cached(
            "INSERT OR IGNORE INTO entity_edges(src,predicate,dst,memory,valid_from,invalid_at,known_at,privacy)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        )?;

        for row in &records {
            if row.kind == "fact"
                && matches!(row.action.as_str(), "change" | "retract" | "correct")
                && let Some(target) = &row.target
            {
                pending_invalidations.push((row.valid.clone(), target.clone(), row.privacy));
            }
            if row.body.is_empty() || matches!(row.action.as_str(), "retract" | "dispute" | "close")
            {
                continue;
            }
            let mut extraction = extractor::extract_deterministic(&row.body);
            if let Some((snapshot, extra)) = precomputed.remove(&row.id)
                && snapshot.body == row.body
                && snapshot.kind == row.kind
                && snapshot.slot == row.slot
                && snapshot.privacy == row.privacy
                && Scope::new(db, &at, row.privacy, None)
                    .current(&row.kind, &row.slot)?
                    .is_some_and(|head| head.id == row.id && head.seq == snapshot.seq)
            {
                extraction = merge_extractions(extraction, extra);
            }
            if extraction.entities.is_empty() && extraction.edges.is_empty() {
                continue;
            }

            distinct_entities.clear();
            seen_ent_ids.clear();

            for ent in &extraction.entities {
                let cache_key = (row.privacy, ent.kind.clone(), ent.canonical.clone());
                let eid = match entity_id_cache.get(&cache_key) {
                    Some(existing) => existing.clone(),
                    None => {
                        let computed = entity_id(row.privacy, &ent.kind, &ent.canonical);
                        insert_entity.execute(params![
                            &computed,
                            &ent.canonical,
                            &ent.kind,
                            row.privacy
                        ])?;
                        entity_id_cache.insert(cache_key, computed.clone());
                        computed
                    }
                };
                pending_mentions.push((
                    eid.clone(),
                    row.id.clone(),
                    ent.start as i64,
                    ent.end as i64,
                ));
                for alias in &ent.aliases {
                    if !alias.is_empty() {
                        insert_alias.execute(params![&eid, alias, &row.id])?;
                    }
                }
                if seen_ent_ids.insert(eid.clone()) {
                    distinct_entities.push((eid, ent.kind.clone()));
                }
            }

            if !extraction.edges.is_empty() {
                let known_at = row.decided.as_deref().unwrap_or(&row.known);
                for edge in &extraction.edges {
                    let src_key = (
                        row.privacy,
                        edge.src_kind.clone(),
                        edge.src_canonical.clone(),
                    );
                    let src_id = match entity_id_cache.get(&src_key) {
                        Some(existing) => existing.clone(),
                        None => {
                            let computed =
                                entity_id(row.privacy, &edge.src_kind, &edge.src_canonical);
                            insert_entity.execute(params![
                                &computed,
                                &edge.src_canonical,
                                &edge.src_kind,
                                row.privacy
                            ])?;
                            entity_id_cache.insert(src_key, computed.clone());
                            computed
                        }
                    };
                    let dst_key = (
                        row.privacy,
                        edge.dst_kind.clone(),
                        edge.dst_canonical.clone(),
                    );
                    let dst_id = match entity_id_cache.get(&dst_key) {
                        Some(existing) => existing.clone(),
                        None => {
                            let computed =
                                entity_id(row.privacy, &edge.dst_kind, &edge.dst_canonical);
                            insert_entity.execute(params![
                                &computed,
                                &edge.dst_canonical,
                                &edge.dst_kind,
                                row.privacy
                            ])?;
                            entity_id_cache.insert(dst_key, computed.clone());
                            computed
                        }
                    };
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
            }

            for (eid, kind) in &distinct_entities {
                let weight = entity_link_weight(kind);
                let ring = recent_by_entity
                    .entry(eid.clone())
                    .or_insert_with(|| EntityPeerRing {
                        origin: format!("entity:{eid}"),
                        peers: VecDeque::with_capacity(MAX_ENTITY_PEERS),
                    });
                for peer in &ring.peers {
                    if peer != &row.id {
                        pending_links.push((
                            row.id.clone(),
                            peer.clone(),
                            weight,
                            ring.origin.clone(),
                        ));
                        pending_links.push((
                            peer.clone(),
                            row.id.clone(),
                            weight,
                            ring.origin.clone(),
                        ));
                    }
                }
                if ring.peers.len() >= MAX_ENTITY_PEERS {
                    ring.peers.pop_front();
                }
                ring.peers.push_back(row.id.clone());
            }

            if pending_mentions.len() >= BATCH_CHUNK * 4 {
                flush_mentions(db, &mention_batch_sql, &mut pending_mentions)?;
            }
            if pending_links.len() >= BATCH_CHUNK * 4 {
                flush_links(db, &link_batch_sql, &mut pending_links)?;
            }
        }
    }

    flush_mentions(db, &mention_batch_sql, &mut pending_mentions)?;
    flush_links(db, &link_batch_sql, &mut pending_links)?;

    if !pending_invalidations.is_empty() {
        let mut invalidate_edge = db.prepare_cached(
            "UPDATE entity_edges SET invalid_at=?1
             WHERE memory=?2 AND privacy=?3 AND (invalid_at IS NULL OR invalid_at>?1)",
        )?;
        for (valid, target, privacy) in pending_invalidations {
            invalidate_edge.execute(params![valid, target, privacy])?;
        }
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
    ledger.write(|db| rebuild_graph_commit(db, HashMap::new()))
}

/// Rebuild the derived entity & association graph with a custom [`EntityExtractor`] hook.
/// Recheck the current version, supporting evidence and expiry immediately
/// before each external call. Never keep a SQLite transaction open across it.
pub fn rebuild_graph_with(ledger: &Ledger, extractor: &dyn EntityExtractor) -> Result<Value> {
    let candidates = ledger.read(|db| {
        ids(
            db,
            "SELECT id FROM memories WHERE state='active' AND privacy IN (0,1)
         AND action NOT IN ('retract','dispute','close') AND body<>'' ORDER BY seq",
            [],
        )
    })?;
    let mut precomputed = HashMap::new();
    for key in candidates {
        let current = ledger.read(|db| {
            let Some(row) = by_id(db, &key)? else {
                return Ok(None);
            };
            if !(0..=1).contains(&row.privacy) || row.state != "active" {
                return Ok(None);
            }
            let at = now();
            let scope = Scope::new(db, &at, row.privacy, None);
            Ok(scope
                .current(&row.kind, &row.slot)?
                .filter(|head| head.id == key))
        })?;
        let Some(row) = current else { continue };
        let verify = || {
            ledger
                .read(|db| {
                    let at = now();
                    Ok(Scope::new(db, &at, row.privacy, None)
                        .current(&row.kind, &row.slot)?
                        .is_some_and(|head| {
                            head.id == key
                                && head.seq == row.seq
                                && head.privacy == row.privacy
                                && head.body == row.body
                        }))
                })
                .unwrap_or(false)
        };
        let extra =
            extractor.extract_verified(&row.body, &row.kind, &row.slot, row.privacy, &verify)?;
        if !extra.entities.is_empty() || !extra.edges.is_empty() {
            precomputed.insert(key, (row, extra));
        }
    }
    ledger.write(|db| rebuild_graph_commit(db, precomputed))
}
