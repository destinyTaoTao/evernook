//! Graph retriever lane: seed entity match -> 1-2 hop bi-temporal entity edge
//! expansion -> bounded Personalized PageRank (<=200 nodes, <=3 iterations)
//! over `memory_links`, with strict per-node/per-edge visibility verification.
use super::extractor::query_candidates;
use crate::{
    pipeline::{Lane, LaneOutput, RetrievalContext, Retriever, ScoredGraph},
    record::{Record, by_id},
    visibility::Scope,
};
use evernook_storage::Result;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

const MAX_SEED_ENTITIES: usize = 16;
const MAX_HOP1_ENTITIES: usize = 32;
const MAX_DIRECT_MEMORIES: usize = 64;
const MAX_PPR_NODES: usize = 200;
const PPR_ITERS: usize = 3;
const PPR_DAMPING: f64 = 0.75;
const MAX_GRAPH_RESULTS: usize = 24;

pub(crate) struct GraphRetriever;

fn is_retrievable_kind(kind: &str) -> bool {
    matches!(kind, "episode" | "fact" | "experience" | "insight")
}

/// Validate that a candidate memory ID is currently active, within `scope.ceiling`,
/// retrievable, not excluded, and passes full current-head & citation checks.
fn verify_current(
    scope: &Scope<'_>,
    id: &str,
    checked: &mut HashMap<String, Option<Record>>,
) -> Result<Option<Record>> {
    if let Some(cached) = checked.get(id) {
        return Ok(cached.clone());
    }
    let resolved = match by_id(scope.db, id)? {
        Some(row)
            if row.state == "active"
                && row.privacy <= scope.ceiling
                && is_retrievable_kind(&row.kind)
                && scope
                    .current(&row.kind, &row.slot)?
                    .is_some_and(|head| head.id == row.id) =>
        {
            Some(row)
        }
        _ => None,
    };
    checked.insert(id.to_owned(), resolved.clone());
    Ok(resolved)
}

fn find_seed_entities(
    scope: &Scope<'_>,
    terms: &[String],
    checked: &mut HashMap<String, Option<Record>>,
) -> Result<Vec<String>> {
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let encoded = serde_json::to_string(terms)?;
    let mut seeds = Vec::new();
    let mut seen = HashSet::new();

    // 1. Canonical entity matches within the caller's privacy ceiling.
    {
        let mut stmt = scope.db.prepare_cached(
            "WITH q AS (SELECT value FROM json_each(?1))
             SELECT e.id FROM entities e
             WHERE e.privacy <= ?2 AND e.canonical IN (SELECT value FROM q)
             ORDER BY e.privacy ASC, e.id ASC
             LIMIT ?3",
        )?;
        for row in stmt.query_map(
            params![&encoded, scope.ceiling, MAX_SEED_ENTITIES as i64],
            |r| r.get::<_, String>(0),
        )? {
            let eid = row?;
            if seen.insert(eid.clone()) {
                seeds.push(eid);
            }
        }
    }

    // 2. Alias matches: only admit an entity via an alias if at least one
    // backing memory for that alias is currently visible in `scope`.
    if seeds.len() < MAX_SEED_ENTITIES {
        let alias_rows: Vec<(String, String)> = {
            let mut stmt = scope.db.prepare_cached(
                "WITH q AS (SELECT value FROM json_each(?1))
                 SELECT a.entity, a.memory FROM entity_aliases a
                 JOIN entities e ON e.id = a.entity
                 WHERE e.privacy <= ?2 AND a.alias IN (SELECT value FROM q)
                 ORDER BY e.privacy ASC, a.entity ASC
                 LIMIT 64",
            )?;
            stmt.query_map(params![&encoded, scope.ceiling], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (eid, mem_id) in alias_rows {
            if seeds.len() >= MAX_SEED_ENTITIES {
                break;
            }
            if seen.contains(&eid) {
                continue;
            }
            if verify_current(scope, &mem_id, checked)?.is_some() && seen.insert(eid.clone()) {
                seeds.push(eid);
            }
        }
    }

    Ok(seeds)
}

fn fetch_entity_mentions(
    scope: &Scope<'_>,
    entities: &[String],
    limit: usize,
) -> Result<Vec<String>> {
    if entities.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let encoded = serde_json::to_string(entities)?;
    let mut stmt = scope.db.prepare_cached(
        "SELECT DISTINCT em.memory FROM entity_mentions em
         JOIN memories m ON m.id = em.memory
         WHERE em.entity IN (SELECT value FROM json_each(?1))
           AND m.state = 'active' AND m.privacy <= ?2
           AND m.kind IN ('episode','fact','experience','insight')
         ORDER BY m.seq DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![encoded, scope.ceiling, limit as i64], |r| {
        r.get::<_, String>(0)
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn fetch_entity_edges(
    scope: &Scope<'_>,
    entities: &[String],
    limit: usize,
    checked: &mut HashMap<String, Option<Record>>,
) -> Result<Vec<(String, String, String)>> {
    if entities.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let encoded = serde_json::to_string(entities)?;
    // Do not drop edges via stored `e.invalid_at > ?3` in SQL: under clock
    // rollback a future-decided revision may have stamped `invalid_at` while
    // `scope.current` still selects this memory. Use `invalid_at` only as a
    // sort hint and verify every candidate through `verify_current` before
    // counting it against `limit`.
    let mut stmt = scope.db.prepare_cached(
        "WITH seeds AS (SELECT value FROM json_each(?1))
         SELECT e.src, e.dst, e.memory FROM entity_edges e
         JOIN memories m ON m.id = e.memory
         WHERE e.privacy <= ?2
           AND e.valid_from <= CASE WHEN m.kind = 'fact' THEN ?3 ELSE ?4 END
           AND e.known_at <= ?4
           AND m.state = 'active'
           AND m.kind IN ('episode','fact','experience','insight')
           AND (e.src IN seeds OR e.dst IN seeds)
         ORDER BY CASE WHEN e.invalid_at IS NULL OR e.invalid_at > ?3 THEN 0 ELSE 1 END,
                  e.valid_from DESC, e.known_at DESC",
    )?;
    let mut rows = stmt.query(params![
        encoded,
        scope.ceiling,
        scope.fact_valid_at,
        scope.at
    ])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let src: String = row.get(0)?;
        let dst: String = row.get(1)?;
        let mem_id: String = row.get(2)?;
        if verify_current(scope, &mem_id, checked)?.is_none() {
            continue;
        }
        out.push((src, dst, mem_id));
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

fn run_ppr(
    nodes: &[String],
    seeds: &HashMap<String, f64>,
    adj: &HashMap<String, Vec<(String, f64)>>,
) -> HashMap<String, f64> {
    let total_seed: f64 = seeds.values().copied().sum();
    if total_seed <= 0.0 || nodes.is_empty() {
        return HashMap::new();
    }
    let p0: HashMap<&str, f64> = seeds
        .iter()
        .map(|(id, &w)| (id.as_str(), w / total_seed))
        .collect();
    let mut rank: HashMap<&str, f64> = nodes
        .iter()
        .map(|id| (id.as_str(), p0.get(id.as_str()).copied().unwrap_or(0.0)))
        .collect();

    for _ in 0..PPR_ITERS {
        let mut next: HashMap<&str, f64> = nodes
            .iter()
            .map(|id| {
                (
                    id.as_str(),
                    (1.0 - PPR_DAMPING) * p0.get(id.as_str()).copied().unwrap_or(0.0),
                )
            })
            .collect();
        let mut dangling = 0.0f64;
        for id in nodes {
            let cur = rank.get(id.as_str()).copied().unwrap_or(0.0);
            if cur <= 0.0 {
                continue;
            }
            let Some(neighbors) = adj.get(id).filter(|v| !v.is_empty()) else {
                dangling += cur;
                continue;
            };
            let out_sum: f64 = neighbors.iter().map(|(_, w)| *w).sum();
            if out_sum <= 0.0 {
                dangling += cur;
                continue;
            }
            for (dst, w) in neighbors {
                if let Some(slot) = next.get_mut(dst.as_str()) {
                    *slot += PPR_DAMPING * cur * (*w / out_sum);
                }
            }
        }
        if dangling > 0.0 {
            for (&id, &base) in &p0 {
                if let Some(slot) = next.get_mut(id) {
                    *slot += PPR_DAMPING * dangling * base;
                }
            }
        }
        rank = next;
    }

    rank.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

impl Retriever for GraphRetriever {
    fn lane(&self) -> Lane {
        Lane::Graph
    }

    fn retrieve(&self, ctx: &RetrievalContext<'_>) -> Result<LaneOutput> {
        let terms = query_candidates(ctx.query);
        if terms.is_empty() {
            return Ok(LaneOutput::Graph(Vec::new()));
        }
        let mut checked: HashMap<String, Option<Record>> = HashMap::new();
        let seed_entities = find_seed_entities(ctx.scope, &terms, &mut checked)?;
        if seed_entities.is_empty() {
            return Ok(LaneOutput::Graph(Vec::new()));
        }

        let mut verified_records: HashMap<String, Record> = HashMap::new();
        let mut seed_weights: HashMap<String, f64> = HashMap::new();

        let mut admit = |id: &str,
                         weight: f64,
                         verified: &mut HashMap<String, Record>,
                         checked: &mut HashMap<String, Option<Record>>|
         -> Result<bool> {
            if verified.len() >= MAX_PPR_NODES && !verified.contains_key(id) {
                return Ok(false);
            }
            if let Some(row) = verify_current(ctx.scope, id, checked)? {
                verified.entry(row.id.clone()).or_insert(row);
                let entry = seed_weights.entry(id.to_owned()).or_insert(0.0);
                if weight > *entry {
                    *entry = weight;
                }
                return Ok(true);
            }
            Ok(false)
        };

        // Hop 0: direct mentions of matched seed entities.
        for mem_id in fetch_entity_mentions(ctx.scope, &seed_entities, MAX_DIRECT_MEMORIES)? {
            admit(&mem_id, 1.0, &mut verified_records, &mut checked)?;
        }

        // Hop 1: traverse entity_edges whose backing memory is currently visible.
        let seed_set: HashSet<&str> = seed_entities.iter().map(String::as_str).collect();
        let mut hop1_entities: Vec<String> = Vec::new();
        let mut hop1_seen: HashSet<String> = seed_entities.iter().cloned().collect();
        let hop1_edges = fetch_entity_edges(ctx.scope, &seed_entities, 128, &mut checked)?;
        for (src, dst, mem_id) in hop1_edges {
            // Never traverse across a retracted, hidden, expired, or unauthorized edge!
            if !admit(&mem_id, 0.75, &mut verified_records, &mut checked)? {
                continue;
            }
            for neighbor in [src, dst] {
                if !seed_set.contains(neighbor.as_str())
                    && hop1_entities.len() < MAX_HOP1_ENTITIES
                    && hop1_seen.insert(neighbor.clone())
                {
                    hop1_entities.push(neighbor);
                }
            }
        }
        if !hop1_entities.is_empty() && verified_records.len() < MAX_PPR_NODES {
            let rem = MAX_PPR_NODES.saturating_sub(verified_records.len()).min(64);
            for mem_id in fetch_entity_mentions(ctx.scope, &hop1_entities, rem)? {
                admit(&mem_id, 0.55, &mut verified_records, &mut checked)?;
            }
        }

        // Hop 2: expand one more hop along currently visible entity_edges.
        if !hop1_entities.is_empty() && verified_records.len() < MAX_PPR_NODES {
            let mut hop2_entities: Vec<String> = Vec::new();
            let hop2_edges = fetch_entity_edges(ctx.scope, &hop1_entities, 128, &mut checked)?;
            for (src, dst, mem_id) in hop2_edges {
                if !admit(&mem_id, 0.35, &mut verified_records, &mut checked)? {
                    continue;
                }
                for neighbor in [src, dst] {
                    if hop2_entities.len() < MAX_HOP1_ENTITIES && hop1_seen.insert(neighbor.clone())
                    {
                        hop2_entities.push(neighbor);
                    }
                }
            }
            if !hop2_entities.is_empty() && verified_records.len() < MAX_PPR_NODES {
                let rem = MAX_PPR_NODES.saturating_sub(verified_records.len()).min(48);
                for mem_id in fetch_entity_mentions(ctx.scope, &hop2_entities, rem)? {
                    admit(&mem_id, 0.25, &mut verified_records, &mut checked)?;
                }
            }
        }

        if verified_records.is_empty() {
            return Ok(LaneOutput::Graph(Vec::new()));
        }

        // Expand bounded 1-step associative neighborhood over `memory_links` (<= MAX_PPR_NODES)
        // verifying EVERY neighbor against `scope.current` so private/retracted nodes never enter.
        let frontier: Vec<String> = verified_records.keys().cloned().collect();
        let frontier_json = serde_json::to_string(&frontier)?;
        let raw_links: Vec<(String, String, f64)> = {
            let mut stmt = ctx.scope.db.prepare_cached(
                "WITH seeds AS (SELECT value FROM json_each(?1))
                 SELECT l.src, l.dst, l.weight FROM memory_links l
                 JOIN memories ms ON ms.id = l.src
                 JOIN memories md ON md.id = l.dst
                 WHERE (l.src IN seeds OR l.dst IN seeds)
                   AND ms.state = 'active' AND ms.privacy <= ?2
                   AND md.state = 'active' AND md.privacy <= ?2
                 ORDER BY l.weight DESC
                 LIMIT 400",
            )?;
            let rows = stmt.query_map(params![frontier_json, ctx.scope.ceiling], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut adj: HashMap<String, Vec<(String, f64)>> = HashMap::new();
        for (src, dst, weight) in raw_links {
            if src == dst || !weight.is_finite() || weight <= 0.0 {
                continue;
            }
            if !verified_records.contains_key(&src) {
                if verified_records.len() >= MAX_PPR_NODES {
                    continue;
                }
                if let Some(row) = verify_current(ctx.scope, &src, &mut checked)? {
                    verified_records.insert(row.id.clone(), row);
                } else {
                    continue;
                }
            }
            if !verified_records.contains_key(&dst) {
                if verified_records.len() >= MAX_PPR_NODES {
                    continue;
                }
                if let Some(row) = verify_current(ctx.scope, &dst, &mut checked)? {
                    verified_records.insert(row.id.clone(), row);
                } else {
                    continue;
                }
            }
            adj.entry(src).or_default().push((dst, weight));
        }

        let nodes: Vec<String> = verified_records.keys().cloned().collect();
        let ppr = run_ppr(&nodes, &seed_weights, &adj);

        let mut scored: Vec<ScoredGraph> = verified_records
            .into_iter()
            .filter_map(|(id, record)| {
                let score = ppr.get(&id).copied().unwrap_or(0.0);
                (score > 0.0).then_some(ScoredGraph { record, score })
            })
            .collect();
        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.record.seq.cmp(&a.record.seq))
                .then_with(|| a.record.id.cmp(&b.record.id))
        });
        scored.truncate(MAX_GRAPH_RESULTS);
        Ok(LaneOutput::Graph(scored))
    }
}
