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

#[derive(Clone, Debug)]
struct EntityRow {
    id: String,
    canonical: String,
    kind: String,
    privacy: i64,
}

fn find_entities(
    db: &Connection,
    tier: i64,
    id: Option<&str>,
    name: Option<&str>,
    kind: Option<&str>,
) -> Result<Vec<EntityRow>> {
    let mut rows = Vec::new();
    if let Some(eid) = id {
        let mut stmt = db.prepare_cached(
            "SELECT id,canonical,kind,privacy FROM entities
             WHERE id=?1 AND privacy<=?2 AND (?3 IS NULL OR kind=?3)",
        )?;
        for r in stmt.query_map(params![eid, tier, kind], |row| {
            Ok(EntityRow {
                id: row.get(0)?,
                canonical: row.get(1)?,
                kind: row.get(2)?,
                privacy: row.get(3)?,
            })
        })? {
            rows.push(r?);
        }
        return Ok(rows);
    }
    let Some(name) = name else {
        return Err("invalid_arguments".into());
    };
    let norm = normalize_text(name);
    if norm.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached(
        "SELECT DISTINCT e.id,e.canonical,e.kind,e.privacy FROM entities e
         WHERE e.privacy<=?1 AND (?2 IS NULL OR e.kind=?2)
           AND (e.canonical=?3 OR EXISTS (
               SELECT 1 FROM entity_aliases a
               WHERE a.entity=e.id AND (a.alias=?3 OR a.alias=?4)))
         ORDER BY e.privacy ASC,e.kind ASC,e.id ASC LIMIT 16",
    )?;
    for r in stmt.query_map(params![tier, kind, &norm, name.trim()], |row| {
        Ok(EntityRow {
            id: row.get(0)?,
            canonical: row.get(1)?,
            kind: row.get(2)?,
            privacy: row.get(3)?,
        })
    })? {
        rows.push(r?);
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
    let matches = find_entities(db, access.tier, lookup.id, lookup.name, lookup.kind)?;
    let mut cache: HashMap<String, Option<Record>> = HashMap::new();
    let mut packet = Packet::new(json!({"entities": [], "truncated": false}), &["entities"]);

    for ent in matches {
        // 1. Collect currently visible mentions for this entity.
        let raw_mentions: Vec<(String, i64, i64)> = {
            let mut stmt = db.prepare_cached(
                "SELECT em.memory,em.start,em.end FROM entity_mentions em
                 JOIN memories m ON m.id=em.memory
                 WHERE em.entity=?1 AND m.state='active' AND m.privacy<=?2
                 ORDER BY m.seq DESC,em.start ASC LIMIT 48",
            )?;
            stmt.query_map(params![&ent.id, access.tier], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut mentions = Vec::new();
        for (mem_id, start, end) in raw_mentions {
            let Some(row) = verify_current_record(&scope, &mem_id, &mut cache)? else {
                continue;
            };
            let text = if access.egress {
                let Ok(redacted) = redact_for_egress(&row.body) else {
                    packet.set_truncated(true);
                    continue;
                };
                redacted
            } else {
                row.body.clone()
            };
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
        let raw_edges: Vec<RawEdgeRow> = {
            let mut stmt = db.prepare_cached(
                "SELECT src,predicate,dst,memory,valid_from,invalid_at,known_at
                 FROM entity_edges
                 WHERE privacy<=?1 AND (src=?2 OR dst=?2)
                   AND valid_from<=?3 AND (invalid_at IS NULL OR invalid_at>?3)
                 ORDER BY valid_from DESC,known_at DESC LIMIT 48",
            )?;
            stmt.query_map(params![access.tier, &ent.id, &at], |r| {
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
        let mut live_edges = Vec::new();
        for edge in raw_edges {
            if verify_current_record(&scope, &edge.memory, &mut cache)?.is_none() {
                continue;
            }
            peer_ids.insert(edge.src.clone());
            peer_ids.insert(edge.dst.clone());
            live_edges.push(edge);
        }
        if mentions.is_empty() && live_edges.is_empty() {
            // Fully retracted, hidden, expired, or unauthorized: omit completely.
            continue;
        }
        let peer_vec: Vec<String> = peer_ids.into_iter().collect();
        let labels = entity_label_map(db, &peer_vec, access.tier)?;
        let mut edges_json = Vec::new();
        for edge in live_edges {
            let (Some(src_ent), Some(dst_ent)) = (labels.get(&edge.src), labels.get(&edge.dst))
            else {
                continue;
            };
            let src_name = if access.egress {
                redact_for_egress(&src_ent.canonical).unwrap_or_default()
            } else {
                src_ent.canonical.clone()
            };
            let dst_name = if access.egress {
                redact_for_egress(&dst_ent.canonical).unwrap_or_default()
            } else {
                dst_ent.canonical.clone()
            };
            edges_json.push(json!({
                "src": edge.src,
                "src_name": src_name,
                "predicate": edge.predicate,
                "dst": edge.dst,
                "dst_name": dst_name,
                "memory_id": edge.memory,
                "valid_from": edge.valid_from,
                "invalid_at": edge.invalid_at,
                "known_at": edge.known_at,
            }));
        }

        // 3. Collect aliases backed by currently visible memories.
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
            if verify_current_record(&scope, &mem_id, &mut cache)?.is_none() {
                continue;
            }
            let safe_alias = if access.egress {
                let Ok(redacted) = redact_for_egress(&alias) else {
                    continue;
                };
                redacted
            } else {
                alias
            };
            if alias_seen.insert(safe_alias.clone()) {
                aliases.push(safe_alias);
            }
        }

        let canonical = if access.egress {
            let Ok(redacted) = redact_for_egress(&ent.canonical) else {
                packet.set_truncated(true);
                continue;
            };
            redacted
        } else {
            ent.canonical.clone()
        };
        let card = json!({
            "id": ent.id,
            "canonical": canonical,
            "kind": ent.kind,
            "privacy": ent.privacy,
            "aliases": aliases,
            "mentions": mentions,
            "edges": edges_json,
        });
        packet.add("entities", card, access.budget, access.budget, false, 1);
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

    let scope = Scope::new(db, &valid_at, access.tier, lookup.exclude);
    let matches = find_entities(db, access.tier, lookup.id, lookup.name, lookup.kind)?;
    if matches.is_empty() {
        return Ok(json!({
            "entities": [],
            "events": [],
            "edges": [],
            "truncated": false
        }));
    }

    let entity_ids: Vec<String> = matches.iter().map(|e| e.id.clone()).collect();
    let encoded_entities = serde_json::to_string(&entity_ids)?;

    // Gather all distinct candidate memory IDs linked via mentions or edges.
    let mem_ids: Vec<String> = {
        let mut stmt = db.prepare_cached(
            "WITH target AS (SELECT value FROM json_each(?1))
             SELECT DISTINCT id FROM (
                 SELECT em.memory AS id FROM entity_mentions em WHERE em.entity IN target
                 UNION
                 SELECT ee.memory AS id FROM entity_edges ee
                 WHERE ee.privacy<=?2 AND (ee.src IN target OR ee.dst IN target)
             )",
        )?;
        stmt.query_map(params![encoded_entities, access.tier], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut readable_records: Vec<(Record, String)> = Vec::new();
    let mut readable_ids: HashSet<String> = HashSet::new();
    for mid in mem_ids {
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
        readable_ids.insert(row.id.clone());
        readable_records.push((row, status));
    }

    if readable_records.is_empty() {
        return Ok(json!({
            "entities": [],
            "events": [],
            "edges": [],
            "truncated": false
        }));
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

    let mut packet = Packet::new(
        json!({"entities": [], "events": [], "edges": [], "truncated": false}),
        &["entities", "events", "edges"],
    );

    for ent in &matches {
        let canonical = if access.egress {
            let Ok(redacted) = redact_for_egress(&ent.canonical) else {
                continue;
            };
            redacted
        } else {
            ent.canonical.clone()
        };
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
        packet.add("events", item, access.budget, access.budget, false, 1);
    }

    let raw_edges: Vec<RawEdgeRow> = {
        let mut stmt = db.prepare_cached(
            "WITH target AS (SELECT value FROM json_each(?1))
             SELECT src,predicate,dst,memory,valid_from,invalid_at,known_at
             FROM entity_edges
             WHERE privacy<=?2 AND known_at<=?3 AND (src IN target OR dst IN target)
             ORDER BY valid_from ASC,known_at ASC LIMIT 64",
        )?;
        stmt.query_map(params![encoded_entities, access.tier, &known_at], |r| {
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
    let mut filtered_edges = Vec::new();
    for edge in raw_edges {
        if !readable_ids.contains(&edge.memory) {
            continue;
        }
        let active_now = edge.valid_from.as_str() <= valid_at.as_str()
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
    for (edge, active_now) in filtered_edges {
        let (Some(src_ent), Some(dst_ent)) = (labels.get(&edge.src), labels.get(&edge.dst)) else {
            continue;
        };
        let src_name = if access.egress {
            redact_for_egress(&src_ent.canonical).unwrap_or_default()
        } else {
            src_ent.canonical.clone()
        };
        let dst_name = if access.egress {
            redact_for_egress(&dst_ent.canonical).unwrap_or_default()
        } else {
            dst_ent.canonical.clone()
        };
        packet.add(
            "edges",
            json!({
                "src": edge.src,
                "src_name": src_name,
                "predicate": edge.predicate,
                "dst": edge.dst,
                "dst_name": dst_name,
                "memory_id": edge.memory,
                "valid_from": edge.valid_from,
                "invalid_at": edge.invalid_at,
                "known_at": edge.known_at,
                "current": active_now,
            }),
            access.budget,
            access.budget,
            false,
            1,
        );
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
