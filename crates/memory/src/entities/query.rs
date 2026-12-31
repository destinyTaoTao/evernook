//! Authorized `entity` and `entity_timeline` read operations.
//! Every returned entity, alias, mention, and edge is re-verified against the
//! caller's privacy ceiling, effective snapshot, and egress redaction policy.
use super::normalize_text;
use crate::{
    arguments as args,
    packet::{Access, Packet, egress_item},
    record::{Record, by_id, fetch_refs},
    redact_for_egress,
    visibility::Scope,
};
use evernook_storage::{Ledger, Result, bounded_text, identifier, now, timestamp};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const MAX_CARD_ROWS: usize = 48;

#[derive(Clone, Debug)]
struct EntityRow {
    id: String,
    canonical: String,
    kind: String,
    privacy: i64,
}

fn egress_text(egress: bool, text: &str) -> Option<String> {
    if egress {
        redact_for_egress(text).ok()
    } else {
        Some(text.to_owned())
    }
}

fn find_entity_by_id(
    db: &Connection,
    tier: i64,
    eid: &str,
    kind: Option<&str>,
) -> Result<Vec<EntityRow>> {
    let mut stmt = db.prepare_cached(
        "SELECT id,canonical,kind,privacy FROM entities
         WHERE id=?1 AND privacy<=?2 AND (?3 IS NULL OR kind=?3)",
    )?;
    let rows = stmt
        .query_map(params![eid, tier, kind], |row| {
            Ok(EntityRow {
                id: row.get(0)?,
                canonical: row.get(1)?,
                kind: row.get(2)?,
                privacy: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Resolve entities by `id` or `name` while verifying that any alias-only match
/// is backed by at least one visible memory satisfying `alias_memory_visible`.
fn find_entities_checked<F>(
    db: &Connection,
    tier: i64,
    id: Option<&str>,
    name: Option<&str>,
    kind: Option<&str>,
    mut alias_memory_visible: F,
) -> Result<Vec<EntityRow>>
where
    F: FnMut(&str) -> Result<bool>,
{
    if let Some(eid) = id {
        return find_entity_by_id(db, tier, eid, kind);
    }
    let Some(name) = name else {
        return Err("invalid_arguments".into());
    };
    let norm = normalize_text(name);
    if norm.is_empty() {
        return Ok(Vec::new());
    }

    let mut rows: Vec<EntityRow> = {
        let mut stmt = db.prepare_cached(
            "SELECT id,canonical,kind,privacy FROM entities
             WHERE privacy<=?1 AND (?2 IS NULL OR kind=?2) AND canonical=?3
             ORDER BY privacy ASC,kind ASC,id ASC LIMIT 16",
        )?;
        stmt.query_map(params![tier, kind, &norm], |row| {
            Ok(EntityRow {
                id: row.get(0)?,
                canonical: row.get(1)?,
                kind: row.get(2)?,
                privacy: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };

    if rows.len() < 16 {
        let mut seen: HashSet<String> = rows.iter().map(|e| e.id.clone()).collect();
        let alias_candidates: Vec<(EntityRow, String)> = {
            let mut stmt = db.prepare_cached(
                "SELECT e.id,e.canonical,e.kind,e.privacy,a.memory
                 FROM entity_aliases a
                 JOIN entities e ON e.id=a.entity
                 WHERE e.privacy<=?1 AND (?2 IS NULL OR e.kind=?2)
                   AND e.canonical<>?3 AND (a.alias=?3 OR a.alias=?4)
                 ORDER BY e.privacy ASC,e.kind ASC,e.id ASC",
            )?;
            stmt.query_map(params![tier, kind, &norm, name.trim()], |row| {
                Ok((
                    EntityRow {
                        id: row.get(0)?,
                        canonical: row.get(1)?,
                        kind: row.get(2)?,
                        privacy: row.get(3)?,
                    },
                    row.get::<_, String>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (ent, mem_id) in alias_candidates {
            if rows.len() >= 16 {
                break;
            }
            if seen.contains(&ent.id) {
                continue;
            }
            if alias_memory_visible(&mem_id)? && seen.insert(ent.id.clone()) {
                rows.push(ent);
            }
        }
        rows.sort_by(|a, b| {
            a.privacy
                .cmp(&b.privacy)
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    Ok(rows)
}

fn entity_label_map(
    db: &Connection,
    ids: &[String],
    tier: i64,
) -> Result<HashMap<String, EntityRow>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let encoded = serde_json::to_string(ids)?;
    let mut stmt = db.prepare_cached(
        "SELECT id,canonical,kind,privacy FROM entities
         WHERE id IN (SELECT value FROM json_each(?1)) AND privacy<=?2",
    )?;
    let map = stmt
        .query_map(params![encoded, tier], |row| {
            let e = EntityRow {
                id: row.get(0)?,
                canonical: row.get(1)?,
                kind: row.get(2)?,
                privacy: row.get(3)?,
            };
            Ok((e.id.clone(), e))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(map)
}

fn verify_current_record(
    scope: &Scope<'_>,
    id: &str,
    cache: &mut HashMap<String, Option<Record>>,
) -> Result<Option<Record>> {
    if let Some(found) = cache.get(id) {
        return Ok(found.clone());
    }
    let row = match by_id(scope.db, id)? {
        Some(m)
            if m.state == "active"
                && m.privacy <= scope.ceiling
                && scope
                    .current(&m.kind, &m.slot)?
                    .is_some_and(|head| head.id == m.id) =>
        {
            Some(m)
        }
        _ => None,
    };
    cache.insert(id.to_owned(), row.clone());
    Ok(row)
}

struct EntityLookup<'a> {
    id: Option<&'a str>,
    name: Option<&'a str>,
    kind: Option<&'a str>,
    exclude: Option<&'a str>,
}

struct RawEdgeRow {
    src: String,
    predicate: String,
    dst: String,
    memory: String,
    valid_from: String,
    invalid_at: Option<String>,
    known_at: String,
}

/// The stored invalid_at is a present-day index hint. A later correction,
/// change or retraction can backdate it. At a knowledge cutoff only a
/// readable revision known by then may shorten the original expiry.
fn visible_end(scope: &Scope<'_>, row: &Record) -> Result<Option<String>> {
    let mut end = row.expires.clone();
    if row.kind == "fact" {
        let mut revisions = scope.db.prepare_cached(
            "SELECT id FROM memories WHERE target=?1 AND privacy=?2
               AND kind='fact' AND state='active' AND decided<=?3
               AND action IN ('change','correct','retract','dispute')",
        )?;
        for key in revisions.query_map(params![row.id, row.privacy, scope.at], |r| {
            r.get::<_, String>(0)
        })? {
            if let Some(next) = scope.readable(&key?)?
                && end.as_ref().is_none_or(|expiry| next.valid < *expiry)
            {
                end = Some(next.valid);
            }
        }
    }
    Ok(end)
}

fn parse_lookup(data: &Value) -> Result<EntityLookup<'_>> {
    let id = args::optional(data, "id")?;
    let name = args::optional(data, "name")?;
    let kind = args::optional(data, "kind")?;
    let exclude = args::optional(data, "exclude_evidence")?;
    if id.is_none() && name.is_none() {
        return Err("invalid_arguments".into());
    }
    if let Some(v) = id {
        identifier(v)?;
    }
    if let Some(v) = name {
        bounded_text(v, 160, false)?;
    }
    if let Some(v) = kind {
        identifier(v)?;
    }
    if let Some(v) = exclude {
        identifier(v)?;
    }
    Ok(EntityLookup {
        id,
        name,
        kind,
        exclude,
    })
}

/// Authorized read of current visible entities, their aliases, current mentions,
/// and active bi-temporal relations. Never reveals Private or fully-retracted entities.
pub(crate) fn read_entity_in(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(
        data,
        &[],
        &["id", "name", "kind", "budget", "egress", "exclude_evidence"],
    )?;
    let lookup = parse_lookup(data)?;
    let access = Access::read(db, token, data, 8192)?;
    let at = now();
    let scope = Scope::new(db, &at, access.tier, lookup.exclude);
    let mut cache: HashMap<String, Option<Record>> = HashMap::new();
    let matches = find_entities_checked(
        db,
        access.tier,
        lookup.id,
        lookup.name,
        lookup.kind,
        |mem_id| {
            let Some(row) = verify_current_record(&scope, mem_id, &mut cache)? else {
                return Ok(false);
            };
            Ok(!access.egress || redact_for_egress(&row.body).is_ok())
        },
    )?;
    let mut packet = Packet::new(json!({"entities": [], "truncated": false}), &["entities"]);

    for ent in matches {
        // 1. Collect currently visible mentions for this entity.
        let mut mention_stmt = db.prepare_cached(
            "SELECT em.memory,em.start,em.end FROM entity_mentions em
                 JOIN memories m ON m.id=em.memory
                 WHERE em.entity=?1 AND m.state='active' AND m.privacy<=?2
                 ORDER BY m.seq DESC,em.start ASC",
        )?;
        let raw_mentions = mention_stmt.query_map(params![&ent.id, access.tier], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut mentions = Vec::new();
        for mention in raw_mentions {
            let (mem_id, start, end) = mention?;
            let Some(row) = verify_current_record(&scope, &mem_id, &mut cache)? else {
                continue;
            };
            let Some(text) = egress_text(access.egress, &row.body) else {
                packet.set_truncated(true);
                continue;
            };
            if mentions.len() == MAX_CARD_ROWS {
                packet.set_truncated(true);
                break;
            }
            let mut item = json!({
                "memory_id": row.id,
                "kind": row.kind,
                "topic": row.topic,
                "start": start,
                "end": end,
                "valid_at": row.valid,
                "known_at": row.decided,
                "text": text,
            });
            if row.kind == "fact" && access.egress {
                item["fact_key"] = json!(format!("fact:{}", row.id));
            }
            mentions.push(item);
        }

        // 2. Collect currently visible bi-temporal edges touching this entity.
        let mut edge_stmt = db.prepare_cached(
            "SELECT src,predicate,dst,memory,valid_from,invalid_at,known_at
                 FROM entity_edges
                 WHERE privacy<=?1 AND (src=?2 OR dst=?2)
                   AND valid_from<=?3 AND (invalid_at IS NULL OR invalid_at>?3)
                 ORDER BY valid_from DESC,known_at DESC,memory,src,predicate,dst",
        )?;
        let raw_edges = edge_stmt.query_map(params![access.tier, &ent.id, &at], |r| {
            Ok(RawEdgeRow {
                src: r.get(0)?,
                predicate: r.get(1)?,
                dst: r.get(2)?,
                memory: r.get(3)?,
                valid_from: r.get(4)?,
                invalid_at: r.get(5)?,
                known_at: r.get(6)?,
            })
        })?;
        let mut peer_ids = HashSet::new();
        let mut live_edges = Vec::new();
        for edge in raw_edges {
            let mut edge = edge?;
            let Some(row) = verify_current_record(&scope, &edge.memory, &mut cache)? else {
                continue;
            };
            if access.egress && redact_for_egress(&row.body).is_err() {
                packet.set_truncated(true);
                continue;
            }
            if live_edges.len() == MAX_CARD_ROWS {
                packet.set_truncated(true);
                break;
            }
            edge.invalid_at = visible_end(&scope, &row)?;
            peer_ids.insert(edge.src.clone());
            peer_ids.insert(edge.dst.clone());
            live_edges.push(edge);
        }
        let peer_vec: Vec<String> = peer_ids.into_iter().collect();
        let labels = entity_label_map(db, &peer_vec, access.tier)?;
        let mut edges_json = Vec::new();
        for edge in live_edges {
            let (Some(src_ent), Some(dst_ent)) = (labels.get(&edge.src), labels.get(&edge.dst))
            else {
                continue;
            };
            let (Some(src_name), Some(dst_name), Some(predicate)) = (
                egress_text(access.egress, &src_ent.canonical),
                egress_text(access.egress, &dst_ent.canonical),
                egress_text(access.egress, &edge.predicate),
            ) else {
                packet.set_truncated(true);
                continue;
            };
            edges_json.push(json!({
                "src": edge.src,
                "src_name": src_name,
                "predicate": predicate,
                "dst": edge.dst,
                "dst_name": dst_name,
                "memory_id": edge.memory,
                "valid_from": edge.valid_from,
                "invalid_at": edge.invalid_at,
                "known_at": edge.known_at,
            }));
        }
        if mentions.is_empty() && edges_json.is_empty() {
            // Fully retracted, hidden, expired, egress-blocked, or unauthorized: omit completely.
            continue;
        }

        // 3. Collect aliases backed by currently visible, egress-safe memories.
        let raw_aliases: Vec<(String, String)> = {
            let mut stmt = db.prepare_cached(
                "SELECT alias,memory FROM entity_aliases WHERE entity=?1 ORDER BY alias ASC",
            )?;
            stmt.query_map([&ent.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut aliases = Vec::new();
        let mut alias_seen = HashSet::new();
        for (alias, mem_id) in raw_aliases {
            let Some(row) = verify_current_record(&scope, &mem_id, &mut cache)? else {
                continue;
            };
            if access.egress && redact_for_egress(&row.body).is_err() {
                continue;
            }
            let Some(safe_alias) = egress_text(access.egress, &alias) else {
                continue;
            };
            if alias_seen.insert(safe_alias.clone()) {
                aliases.push(safe_alias);
            }
        }

        let Some(canonical) = egress_text(access.egress, &ent.canonical) else {
            packet.set_truncated(true);
            continue;
        };
        // Pay for the outer separator and reserve byte before filling the
        // card. Interleave recent mentions and relations so neither can
        // consume the entire budget of a high-frequency entity.
        let available = access
            .budget
            .saturating_sub(packet.bytes() + usize::from(!packet.layer("entities").is_empty()) + 1);
        let mut card = Packet::new(
            json!({
                "id": ent.id,
                "canonical": canonical,
                "kind": ent.kind,
                "privacy": ent.privacy,
                "aliases": [],
                "mentions": [],
                "edges": [],
            }),
            &["aliases", "mentions", "edges"],
        );
        let mut mentions = mentions.into_iter();
        let mut edges = edges_json.into_iter();
        let mut aliases = aliases.into_iter().map(Value::String);
        loop {
            let batch = [
                ("mentions", mentions.next()),
                ("edges", edges.next()),
                ("aliases", aliases.next()),
            ];
            if batch.iter().all(|(_, item)| item.is_none()) {
                break;
            }
            for (layer, item) in batch {
                if let Some(item) = item
                    && !card.try_push_raw(layer, item, available)
                {
                    packet.set_truncated(true);
                }
            }
        }
        packet.add(
            "entities",
            card.into_value(),
            access.budget,
            access.budget,
            false,
            1,
        );
    }

    Ok(packet.into_value())
}

/// Authorized bi-temporal timeline for an entity (`entity_timeline`).
/// Shows chronological events and edge intervals across readable memories within
/// the caller's privacy ceiling.
pub(crate) fn entity_timeline_in(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(
        data,
        &[],
        &[
            "id",
            "name",
            "kind",
            "valid_at",
            "known_at",
            "include_historical",
            "budget",
            "egress",
            "exclude_evidence",
        ],
    )?;
    let lookup = parse_lookup(data)?;
    let access = Access::read(db, token, data, 8192)?;
    let include_historical = args::boolean(data, "include_historical", true)?;
    let valid_at = args::optional(data, "valid_at")?
        .map(timestamp)
        .transpose()?
        .unwrap_or_else(now);
    let known_at = args::optional(data, "known_at")?
        .map(timestamp)
        .transpose()?
        .unwrap_or_else(|| valid_at.clone());

    let scope = Scope::new_as_of(db, &known_at, &valid_at, access.tier, lookup.exclude);
    let matches = find_entities_checked(
        db,
        access.tier,
        lookup.id,
        lookup.name,
        lookup.kind,
        |mem_id| {
            let Some(row) = scope.readable(mem_id)? else {
                return Ok(false);
            };
            if row.decided.as_deref().unwrap_or(&row.known) > known_at.as_str() {
                return Ok(false);
            }
            if !include_historical && scope.classify(&row)? != "current" {
                return Ok(false);
            }
            Ok(!access.egress || redact_for_egress(&row.body).is_ok())
        },
    )?;
    if matches.is_empty() {
        return Ok(json!({
            "entities": [],
            "events": [],
            "edges": [],
            "truncated": false
        }));
    }

    let mut packet = Packet::new(
        json!({"entities": [], "events": [], "edges": [], "truncated": false}),
        &["entities", "events", "edges"],
    );

    // Filter out entities whose canonical name cannot cross egress before querying.
    let mut safe_matches: Vec<(EntityRow, String)> = Vec::new();
    for ent in matches {
        let Some(canonical) = egress_text(access.egress, &ent.canonical) else {
            packet.set_truncated(true);
            continue;
        };
        safe_matches.push((ent, canonical));
    }
    if safe_matches.is_empty() {
        return Ok(packet.into_value());
    }

    let entity_ids: Vec<String> = safe_matches.iter().map(|(e, _)| e.id.clone()).collect();
    let encoded_entities = serde_json::to_string(&entity_ids)?;

    // Gather candidate (memory, entity) pairs linked via mentions or edges.
    let mention_links: Vec<(String, String)> = {
        let mut stmt = db.prepare_cached(
            "WITH target AS (SELECT value FROM json_each(?1))
             SELECT DISTINCT em.memory, em.entity FROM entity_mentions em
             WHERE em.entity IN target",
        )?;
        stmt.query_map([&encoded_entities], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let raw_edges: Vec<RawEdgeRow> = {
        let mut stmt = db.prepare_cached(
            "WITH target AS (SELECT value FROM json_each(?1))
             SELECT src,predicate,dst,memory,valid_from,invalid_at,known_at
             FROM entity_edges
             WHERE privacy<=?2 AND known_at<=?3 AND (src IN target OR dst IN target)
             ORDER BY valid_from ASC,known_at ASC LIMIT 64",
        )?;
        stmt.query_map(params![&encoded_entities, access.tier, &known_at], |r| {
            Ok(RawEdgeRow {
                src: r.get(0)?,
                predicate: r.get(1)?,
                dst: r.get(2)?,
                memory: r.get(3)?,
                valid_from: r.get(4)?,
                invalid_at: r.get(5)?,
                known_at: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut mem_id_set: HashSet<String> = HashSet::new();
    let mut entities_by_mention: HashMap<String, Vec<String>> = HashMap::new();
    for (mid, eid) in mention_links {
        mem_id_set.insert(mid.clone());
        entities_by_mention.entry(mid).or_default().push(eid);
    }
    for edge in &raw_edges {
        mem_id_set.insert(edge.memory.clone());
    }

    let mut readable_records: Vec<(Record, String)> = Vec::new();
    for mid in mem_id_set {
        let Some(row) = scope.readable(&mid)? else {
            continue;
        };
        if row.decided.as_deref().unwrap_or(&row.known) > known_at.as_str() {
            continue;
        }
        let status = scope.classify(&row)?.to_owned();
        if !include_historical && status != "current" {
            continue;
        }
        readable_records.push((row, status));
    }

    if readable_records.is_empty() {
        return Ok(packet.into_value());
    }

    readable_records.sort_by(|(a, _), (b, _)| {
        a.valid
            .cmp(&b.valid)
            .then_with(|| a.known.cmp(&b.known))
            .then_with(|| a.seq.cmp(&b.seq))
    });

    let keys: Vec<&str> = readable_records
        .iter()
        .map(|(r, _)| r.id.as_str())
        .collect();
    let refs_map = fetch_refs(db, &keys)?;

    let mut surviving_events: Vec<(String, Value)> = Vec::new();
    let mut visible_ends = HashMap::new();
    let mut current_ids: HashSet<String> = HashSet::new();
    for (row, status) in readable_records {
        let sources = refs_map.get(&row.id).cloned().unwrap_or_default();
        let mut item = row.item_with_sources(sources);
        item["topic"] = json!(row.topic);
        item["status"] = json!(status);
        item["current"] = json!(status == "current");
        if access.egress && egress_item(&row.kind, &mut item).is_err() {
            packet.set_truncated(true);
            continue;
        }
        if status == "current" {
            current_ids.insert(row.id.clone());
        }
        visible_ends.insert(row.id.clone(), visible_end(&scope, &row)?);
        surviving_events.push((row.id, item));
    }

    let mut peer_ids = HashSet::new();
    let mut filtered_edges = Vec::new();
    for mut edge in raw_edges {
        let Some(end) = visible_ends.get(&edge.memory) else {
            continue;
        };
        edge.invalid_at = end.clone();
        let active_now = current_ids.contains(&edge.memory)
            && edge.valid_from.as_str() <= valid_at.as_str()
            && edge
                .invalid_at
                .as_deref()
                .is_none_or(|inv| inv > valid_at.as_str());
        if !include_historical && !active_now {
            continue;
        }
        peer_ids.insert(edge.src.clone());
        peer_ids.insert(edge.dst.clone());
        filtered_edges.push((edge, active_now));
    }

    let peer_vec: Vec<String> = peer_ids.into_iter().collect();
    let labels = entity_label_map(db, &peer_vec, access.tier)?;
    let mut surviving_edges: Vec<(String, String, Value)> = Vec::new();
    for (edge, active_now) in filtered_edges {
        let (Some(src_ent), Some(dst_ent)) = (labels.get(&edge.src), labels.get(&edge.dst)) else {
            continue;
        };
        let (Some(src_name), Some(dst_name), Some(predicate)) = (
            egress_text(access.egress, &src_ent.canonical),
            egress_text(access.egress, &dst_ent.canonical),
            egress_text(access.egress, &edge.predicate),
        ) else {
            packet.set_truncated(true);
            continue;
        };
        surviving_edges.push((
            edge.src.clone(),
            edge.dst.clone(),
            json!({
                "src": edge.src,
                "src_name": src_name,
                "predicate": predicate,
                "dst": edge.dst,
                "dst_name": dst_name,
                "memory_id": edge.memory,
                "valid_from": edge.valid_from,
                "invalid_at": edge.invalid_at,
                "known_at": edge.known_at,
                "current": active_now,
            }),
        ));
    }

    // Only emit entities actually referenced by at least one surviving event or edge.
    let mut active_entity_ids: HashSet<String> = HashSet::new();
    for (mid, _) in &surviving_events {
        if let Some(eids) = entities_by_mention.get(mid) {
            for eid in eids {
                active_entity_ids.insert(eid.clone());
            }
        }
    }
    for (src, dst, _) in &surviving_edges {
        active_entity_ids.insert(src.clone());
        active_entity_ids.insert(dst.clone());
    }

    for (ent, canonical) in safe_matches {
        if !active_entity_ids.contains(&ent.id) {
            continue;
        }
        packet.add(
            "entities",
            json!({
                "id": ent.id,
                "canonical": canonical,
                "kind": ent.kind,
                "privacy": ent.privacy,
            }),
            access.budget,
            access.budget,
            false,
            1,
        );
    }
    for (_, item) in surviving_events {
        packet.add("events", item, access.budget, access.budget, false, 1);
    }
    for (_, _, edge_json) in surviving_edges {
        packet.add("edges", edge_json, access.budget, access.budget, false, 1);
    }

    Ok(packet.into_value())
}

/// Public entry point for authorized `entity` read.
pub fn entity(ledger: &Ledger, token: &str, args: &Value) -> Result<Value> {
    ledger.read(|db| read_entity_in(db, token, args))
}

/// Public entry point for authorized `entity_timeline` read.
pub fn entity_timeline(ledger: &Ledger, token: &str, args: &Value) -> Result<Value> {
    ledger.read(|db| entity_timeline_in(db, token, args))
}

/// Catalog listing for Observer `POST /query` and RPC `browse` (`resource="entities"`).
/// Respects `scope.ceiling` and omits entities whose mentions/edges are all hidden,
/// withdrawn, expired, or retracted.
pub(crate) fn catalog_entities(scope: &Scope<'_>, data: &Value) -> Result<Value> {
    let page = crate::catalog::Page::read(data, 2)?;
    let kind = args::optional(data, "kind")?;
    let search = args::optional(data, "search")?
        .map(normalize_text)
        .filter(|s| !s.is_empty());

    let db = scope.db;
    let candidates: Vec<EntityRow> = {
        let mut stmt = db.prepare_cached(
            "SELECT e.id,e.canonical,e.kind,e.privacy FROM entities e
             WHERE e.privacy<=?1 AND (?2 IS NULL OR e.kind=?2)
               AND (?3 IS NULL OR instr(lower(e.canonical), ?3) > 0 OR EXISTS (
                    SELECT 1 FROM entity_aliases a
                    WHERE a.entity=e.id AND instr(lower(a.alias), ?3) > 0))
             ORDER BY e.id ASC",
        )?;
        stmt.query_map(params![scope.ceiling, kind, search], |r| {
            Ok(EntityRow {
                id: r.get(0)?,
                canonical: r.get(1)?,
                kind: r.get(2)?,
                privacy: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut mem_cache: HashMap<String, Option<Record>> = HashMap::new();
    let mut mention_stmt = db.prepare_cached(
        "SELECT DISTINCT em.memory FROM entity_mentions em
         JOIN memories m ON m.id=em.memory
         WHERE em.entity=?1 AND m.state='active' AND m.privacy<=?2",
    )?;
    let mut edge_stmt = db.prepare_cached(
        "SELECT memory FROM entity_edges
         WHERE privacy<=?1 AND (src=?2 OR dst=?2)
           AND valid_from<=?3 AND (invalid_at IS NULL OR invalid_at>?3)",
    )?;
    let mut alias_stmt = db.prepare_cached(
        "SELECT alias,memory FROM entity_aliases WHERE entity=?1 ORDER BY alias ASC",
    )?;

    struct VisibleEntity {
        ent: EntityRow,
        aliases: Vec<String>,
        mentions: usize,
        edges: usize,
        sort_weight: String,
    }

    let mut visible: Vec<VisibleEntity> = Vec::new();
    for ent in candidates {
        let mut mentions = 0usize;
        for row in
            mention_stmt.query_map(params![&ent.id, scope.ceiling], |r| r.get::<_, String>(0))?
        {
            if verify_current_record(scope, &row?, &mut mem_cache)?.is_some() {
                mentions += 1;
            }
        }
        let mut edges = 0usize;
        for row in edge_stmt.query_map(params![scope.ceiling, &ent.id, scope.at], |r| {
            r.get::<_, String>(0)
        })? {
            if verify_current_record(scope, &row?, &mut mem_cache)?.is_some() {
                edges += 1;
            }
        }
        if mentions == 0 && edges == 0 {
            continue;
        }
        let mut aliases = Vec::new();
        let mut seen_alias = HashSet::new();
        for row in alias_stmt.query_map([&ent.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (alias, mem_id) = row?;
            if verify_current_record(scope, &mem_id, &mut mem_cache)?.is_some()
                && seen_alias.insert(alias.clone())
            {
                aliases.push(alias);
            }
        }
        // Prevent alias oracle: if `search` was supplied, only admit this entity
        // when `canonical` or at least one currently-visible alias matches `search`.
        if let Some(needle) = &search {
            let matches_canonical = ent.canonical.to_lowercase().contains(needle.as_str());
            let matches_visible_alias = aliases
                .iter()
                .any(|a| normalize_text(a).contains(needle.as_str()));
            if !matches_canonical && !matches_visible_alias {
                continue;
            }
        }
        let weight = mentions + edges;
        visible.push(VisibleEntity {
            ent,
            aliases,
            mentions,
            edges,
            sort_weight: format!("{weight:010}"),
        });
    }

    // Order by activity DESC, id ASC so the 2-element cursor is strictly ASCII & monotonic.
    visible.sort_by(|a, b| {
        b.sort_weight
            .cmp(&a.sort_weight)
            .then_with(|| a.ent.id.cmp(&b.ent.id))
    });
    let total = visible.len() as i64;
    let mut items: Vec<Value> = Vec::new();
    for item in visible {
        if let Some(cur) = &page.cursor {
            let (cur_weight, cur_id) = (cur[0].as_str(), cur[1].as_str());
            if item.sort_weight.as_str() > cur_weight
                || (item.sort_weight.as_str() == cur_weight && item.ent.id.as_str() <= cur_id)
            {
                continue;
            }
        }
        items.push(json!({
            "id": item.ent.id,
            "canonical": item.ent.canonical,
            "kind": item.ent.kind,
            "aliases": item.aliases,
            "mentions": item.mentions,
            "edges": item.edges,
            "_weight": item.sort_weight,
        }));
        if items.len() > page.limit {
            break;
        }
    }
    let mut out = page.finish(items, total, &["_weight", "id"])?;
    if let Some(arr) = out["items"].as_array_mut() {
        for entry in arr {
            if let Some(obj) = entry.as_object_mut() {
                obj.remove("_weight");
            }
        }
    }
    Ok(out)
}

/// Catalog detail view for Observer `POST /query` and RPC `browse` (`resource="entity_detail"`).
/// Returns entity metadata, readable memories, bi-temporal edges, and chronological timeline.
pub(crate) fn catalog_entity_detail(scope: &Scope<'_>, id: &str) -> Result<Value> {
    let db = scope.db;
    let matches = find_entity_by_id(db, scope.ceiling, id, None)?;
    let Some(ent) = matches.into_iter().next() else {
        return Err("item_unavailable".into());
    };

    let mem_ids: Vec<String> = {
        let mut stmt = db.prepare_cached(
            "SELECT DISTINCT id FROM (
                 SELECT em.memory AS id FROM entity_mentions em WHERE em.entity=?1
                 UNION
                 SELECT ee.memory AS id FROM entity_edges ee
                 WHERE ee.privacy<=?2 AND (ee.src=?1 OR ee.dst=?1)
             )",
        )?;
        stmt.query_map(params![&ent.id, scope.ceiling], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut readable_records: Vec<(Record, String)> = Vec::new();
    let mut visible_ends = HashMap::new();
    let mut current_ids: HashSet<String> = HashSet::new();
    for mid in mem_ids {
        let Some(row) = scope.readable(&mid)? else {
            continue;
        };
        let status = scope.classify(&row)?.to_owned();
        if status == "current" {
            current_ids.insert(row.id.clone());
        }
        visible_ends.insert(row.id.clone(), visible_end(scope, &row)?);
        readable_records.push((row, status));
    }

    if readable_records.is_empty() {
        return Err("item_unavailable".into());
    }

    readable_records.sort_by(|(a, _), (b, _)| {
        b.valid
            .cmp(&a.valid)
            .then_with(|| b.known.cmp(&a.known))
            .then_with(|| b.seq.cmp(&a.seq))
    });

    let mut aliases = Vec::new();
    let mut alias_seen = HashSet::new();
    {
        let mut stmt = db.prepare_cached(
            "SELECT alias,memory FROM entity_aliases WHERE entity=?1 ORDER BY alias ASC",
        )?;
        for row in stmt.query_map([&ent.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (alias, mem_id) = row?;
            if visible_ends.contains_key(&mem_id) && alias_seen.insert(alias.clone()) {
                aliases.push(alias);
            }
        }
    }

    let raw_edges: Vec<RawEdgeRow> = {
        let mut stmt = db.prepare_cached(
            "SELECT src,predicate,dst,memory,valid_from,invalid_at,known_at
             FROM entity_edges
             WHERE privacy<=?1 AND (src=?2 OR dst=?2)
             ORDER BY valid_from ASC,known_at ASC LIMIT 128",
        )?;
        stmt.query_map(params![scope.ceiling, &ent.id], |r| {
            Ok(RawEdgeRow {
                src: r.get(0)?,
                predicate: r.get(1)?,
                dst: r.get(2)?,
                memory: r.get(3)?,
                valid_from: r.get(4)?,
                invalid_at: r.get(5)?,
                known_at: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut peer_ids = HashSet::new();
    let mut visible_edges = Vec::new();
    for mut edge in raw_edges {
        let Some(end) = visible_ends.get(&edge.memory) else {
            continue;
        };
        edge.invalid_at = end.clone();
        peer_ids.insert(edge.src.clone());
        peer_ids.insert(edge.dst.clone());
        visible_edges.push(edge);
    }
    let peer_vec: Vec<String> = peer_ids.into_iter().collect();
    let labels = entity_label_map(db, &peer_vec, scope.ceiling)?;

    let mut edges_json = Vec::new();
    let mut edges_by_memory: HashMap<String, Vec<(String, String, Option<String>)>> =
        HashMap::new();
    for edge in visible_edges {
        let (Some(src_ent), Some(dst_ent)) = (labels.get(&edge.src), labels.get(&edge.dst)) else {
            continue;
        };
        let active_now = current_ids.contains(&edge.memory)
            && edge.valid_from.as_str() <= scope.fact_valid_at
            && edge
                .invalid_at
                .as_deref()
                .is_none_or(|inv| inv > scope.fact_valid_at);
        let other_name = if edge.src == ent.id {
            dst_ent.canonical.clone()
        } else {
            src_ent.canonical.clone()
        };
        edges_by_memory
            .entry(edge.memory.clone())
            .or_default()
            .push((edge.predicate.clone(), other_name, edge.invalid_at.clone()));
        edges_json.push(json!({
            "src": edge.src,
            "src_name": src_ent.canonical,
            "predicate": edge.predicate,
            "dst": edge.dst,
            "dst_name": dst_ent.canonical,
            "memory_id": edge.memory,
            "valid_from": edge.valid_from,
            "invalid_at": edge.invalid_at,
            "known_at": edge.known_at,
            "current": active_now,
        }));
    }

    let memories_json: Vec<Value> = readable_records
        .iter()
        .map(|(row, status)| {
            json!({
                "id": row.id,
                "kind": row.kind,
                "topic": row.topic,
                "state": status,
                "current": status == "current",
                "text": row.body,
                "created_at": row.known,
                "valid_at": row.valid,
            })
        })
        .collect();

    let mut timeline_rows = readable_records;
    timeline_rows.sort_by(|(a, _), (b, _)| {
        a.valid
            .cmp(&b.valid)
            .then_with(|| a.known.cmp(&b.known))
            .then_with(|| a.seq.cmp(&b.seq))
    });
    let mut timeline_json = Vec::new();
    for (row, status) in timeline_rows {
        let known_at = row.decided.as_deref().unwrap_or(&row.known);
        let mut entry = json!({
            "memory_id": row.id,
            "kind": row.kind,
            "topic": row.topic,
            "state": status,
            "current": status == "current",
            "text": row.body,
            "valid_from": row.valid,
            "invalid_at": visible_ends.get(&row.id),
            "known_at": known_at,
        });
        if let Some(first_edge) = edges_by_memory.get(&row.id).and_then(|v| v.first()) {
            entry["predicate"] = json!(first_edge.0);
            entry["other_name"] = json!(first_edge.1);
            if let Some(inv) = &first_edge.2 {
                entry["invalid_at"] = json!(inv);
            }
        }
        timeline_json.push(entry);
    }

    Ok(json!({
        "entity": {
            "id": ent.id,
            "canonical": ent.canonical,
            "kind": ent.kind,
            "aliases": aliases,
        },
        "memories": memories_json,
        "edges": edges_json,
        "timeline": timeline_json,
    }))
}
