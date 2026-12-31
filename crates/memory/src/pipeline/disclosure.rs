//! Progressive disclosure (L0 index cards, L1 summaries, L2 full items) and
//! visibility-rechecked batch item reads (`read_items`).
use crate::{
    arguments as args,
    packet::{Access, Packet, egress_item},
    record::{Record, fetch_refs},
    redact_for_egress, source_span,
    visibility::Scope,
};
use evernook_storage::{Ledger, Result, identifier, now, timestamp};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const INDEX_ABSTRACT_CHARS: usize = 120;
const SUMMARY_TEXT_CHARS: usize = 280;
const MAX_BATCH_READ_IDS: usize = 32;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DetailLevel {
    Index,
    Summary,
    #[default]
    Full,
}

impl DetailLevel {
    pub fn parse(data: &Value) -> Result<Self> {
        match data.get("detail") {
            None | Some(Value::Null) => Ok(Self::Full),
            Some(Value::String(s)) => match s.as_str() {
                "index" => Ok(Self::Index),
                "summary" => Ok(Self::Summary),
                "full" => Ok(Self::Full),
                _ => Err("invalid_detail".into()),
            },
            Some(_) => Err("invalid_detail".into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Summary => "summary",
            Self::Full => "full",
        }
    }
}

fn safe_slot(layer: &str, slot: &str) -> bool {
    match layer {
        "soul" => matches!(
            slot,
            "owner"
                | "tone"
                | "voice"
                | "identity"
                | "boundary"
                | "boundaries"
                | "address"
                | "greeting"
                | "order"
        ),
        "user" => matches!(
            slot,
            "owner" | "answer_detail" | "answer_format" | "technology_tool" | "general_interest"
        ),
        _ => false,
    }
}

fn collapse_and_clip(text: &str, max_chars: usize) -> (String, bool) {
    let mut out = String::new();
    let mut chars = 0usize;
    let mut pending_space = false;
    for word in text.split_whitespace() {
        for ch in word.chars() {
            if pending_space {
                if chars == max_chars {
                    replace_last_with_ellipsis(&mut out);
                    return (out, true);
                }
                out.push(' ');
                chars += 1;
                pending_space = false;
            }
            if chars == max_chars {
                replace_last_with_ellipsis(&mut out);
                return (out, true);
            }
            out.push(ch);
            chars += 1;
        }
        pending_space = true;
    }
    (out, false)
}

fn replace_last_with_ellipsis(s: &mut String) {
    if s.pop().is_some() {
        s.push('…');
    }
}

/// Format a memory record at the requested [`DetailLevel`]. On `egress == true`,
/// redacts the complete body BEFORE clipping so no sensitive token straddling
/// a truncation boundary can leak.
pub(crate) fn memory_payload(
    layer: &str,
    row: &Record,
    sources: Vec<Value>,
    detail: DetailLevel,
    egress: bool,
) -> Result<(Value, bool)> {
    match detail {
        DetailLevel::Full => Ok((row.item_with_sources(sources), egress)),
        DetailLevel::Index => {
            let safe_body = if egress {
                redact_for_egress(&row.body)?
            } else {
                row.body.clone()
            };
            let (abstract_text, _) = collapse_and_clip(&safe_body, INDEX_ABSTRACT_CHARS);
            let mut card = json!({
                "id": row.id,
                "kind": row.kind,
                "topic": row.topic,
                "valid_at": row.valid,
                "known_at": row.decided,
                "expires_at": row.expires,
                "abstract": abstract_text,
                "citations": sources.len(),
            });
            if !egress || safe_slot(layer, &row.slot) {
                card["slot"] = json!(row.slot);
            }
            if row.kind == "fact" && egress {
                card["fact_key"] = json!(format!("fact:{}", row.id));
            }
            Ok((card, false))
        }
        DetailLevel::Summary => {
            let safe_body = if egress {
                redact_for_egress(&row.body)?
            } else {
                row.body.clone()
            };
            let (summary_text, clipped) = collapse_and_clip(&safe_body, SUMMARY_TEXT_CHARS);
            let mut card = json!({
                "id": row.id,
                "kind": row.kind,
                "topic": row.topic,
                "text": summary_text,
                "clipped": clipped,
                "valid_at": row.valid,
                "known_at": row.decided,
                "expires_at": row.expires,
                "action": row.action,
                "privacy": row.privacy,
                "citations": sources.len(),
                "sources": sources,
            });
            if !egress || safe_slot(layer, &row.slot) {
                card["slot"] = json!(row.slot);
            }
            if row.kind == "fact" && egress {
                card["fact_key"] = json!(format!("fact:{}", row.id));
            }
            Ok((card, false))
        }
    }
}

/// Format an evidence item for `Index` or `Summary` disclosure modes.
pub(crate) fn evidence_payload(
    mut item: Value,
    detail: DetailLevel,
    egress: bool,
) -> Result<(Value, bool)> {
    match detail {
        DetailLevel::Full => Ok((item, egress)),
        DetailLevel::Index => {
            let raw = item["text"].as_str().unwrap_or_default();
            let safe_body = if egress {
                redact_for_egress(raw)?
            } else {
                raw.to_owned()
            };
            let (abstract_text, _) = collapse_and_clip(&safe_body, INDEX_ABSTRACT_CHARS);
            let mut card = json!({
                "id": item["id"],
                "kind": "original",
                "role": item["role"],
                "occurred_at": item["occurred_at"],
                "privacy": item["privacy"],
                "abstract": abstract_text,
            });
            if item["pinned"] == true {
                card["pinned"] = Value::Bool(true);
            }
            if item["excerpt"] == true {
                card["excerpt"] = Value::Bool(true);
                card["start"] = item["start"].clone();
                card["end"] = item["end"].clone();
            }
            Ok((card, false))
        }
        DetailLevel::Summary => {
            let raw = item["text"].as_str().unwrap_or_default().to_owned();
            let safe_body = if egress {
                redact_for_egress(&raw)?
            } else {
                raw
            };
            let (summary_text, clipped) = collapse_and_clip(&safe_body, SUMMARY_TEXT_CHARS);
            item["text"] = json!(summary_text);
            item["clipped"] = json!(clipped);
            if egress {
                let map = item.as_object_mut().ok_or("invalid_arguments")?;
                for key in ["entry", "session", "branch"] {
                    map.remove(key);
                }
            }
            Ok((item, false))
        }
    }
}

/// Batch drilldown operation (`read_items`) for progressive disclosure.
/// Re-verifies credentials, privacy tier, source/dependency visibility, and
/// effective version on a single read snapshot. Only facts use `as_of`.
pub(crate) fn read_items_in(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(
        data,
        &["ids"],
        &[
            "include_quotes",
            "budget",
            "egress",
            "exclude_evidence",
            "as_of",
        ],
    )?;
    let access = Access::read(db, token, data, 16384)?;
    let as_of = match &data["as_of"] {
        Value::Null => None,
        Value::String(value) => Some(timestamp(value)?),
        _ => return Err("invalid_timestamp".into()),
    };
    let include_quotes = args::boolean(data, "include_quotes", false)?;
    let exclude = args::optional(data, "exclude_evidence")?;
    if let Some(id) = exclude {
        identifier(id)?;
    }
    let raw_ids = data["ids"].as_array().ok_or("invalid_arguments")?;
    if raw_ids.is_empty() || raw_ids.len() > MAX_BATCH_READ_IDS {
        return Err("invalid_arguments".into());
    }
    let mut requested = Vec::with_capacity(raw_ids.len());
    let mut dedup = HashSet::with_capacity(raw_ids.len());
    for entry in raw_ids {
        let key = entry.as_str().ok_or("invalid_identifier")?;
        identifier(key)?;
        if dedup.insert(key) {
            requested.push(key);
        }
    }

    let at = now();
    let scope = Scope::new(db, &at, access.tier, exclude);
    let historical = as_of
        .as_deref()
        .map(|valid| Scope::new_as_of(db, &at, valid, access.tier, exclude));
    let mut verified = Vec::new();
    for key in requested {
        let Some(row) = scope.readable(key)? else {
            continue;
        };
        // Summaries may depend on a fact. Keep those checks on today's versions.
        let versions = historical
            .as_ref()
            .filter(|_| row.kind == "fact")
            .unwrap_or(&scope);
        if row.state == "active" && versions.classify(&row)? == "current" {
            verified.push(row);
        }
    }

    let mem_keys: Vec<&str> = verified.iter().map(|r| r.id.as_str()).collect();
    let refs = fetch_refs(db, &mem_keys)?;
    let quotes_by_memory = if include_quotes && !mem_keys.is_empty() {
        fetch_quotes(db, &mem_keys, access)?
    } else {
        HashMap::new()
    };

    let mut header = json!({"items": [], "truncated": false});
    if let Some(valid) = as_of {
        header["as_of"] = Value::String(valid);
    }
    let mut packet = Packet::new(header, &["items"]);
    for row in verified {
        let sources = refs.get(&row.id).cloned().unwrap_or_default();
        let mut item = row.item_with_sources(sources);
        item["topic"] = json!(row.topic);
        if access.egress && egress_item(&row.kind, &mut item).is_err() {
            packet.set_truncated(true);
            continue;
        }
        if include_quotes {
            let (quotes, had_omission) = quotes_by_memory
                .get(&row.id)
                .cloned()
                .unwrap_or_else(|| (Vec::new(), false));
            if had_omission {
                packet.set_truncated(true);
            }
            item["quotes"] = Value::Array(quotes);
        }
        packet.add("items", item, access.budget, access.budget, false, 1);
    }
    Ok(packet.into_value())
}

fn fetch_quotes(
    db: &Connection,
    mem_keys: &[&str],
    access: Access,
) -> Result<HashMap<String, (Vec<Value>, bool)>> {
    let encoded = serde_json::to_string(mem_keys)?;
    let mut stmt = db.prepare_cached(
        "SELECT r.memory,e.id,e.role,e.occurred,e.body,r.start,r.end
        FROM refs r JOIN evidence e ON e.id=r.evidence
        WHERE r.memory IN (SELECT value FROM json_each(?1)) AND e.hidden=0 AND e.privacy<=?2
        ORDER BY r.memory,e.occurred,e.id,r.start,r.end",
    )?;
    let mut cursor = stmt.query((encoded, access.tier))?;
    let mut grouped: HashMap<String, (Vec<Value>, bool)> = HashMap::new();
    while let Some(r) = cursor.next()? {
        let memory: String = r.get(0)?;
        let start = r.get::<_, u32>(5)? as usize;
        let end = r.get::<_, u32>(6)? as usize;
        let body: String = r.get(4)?;
        let entry = grouped.entry(memory).or_default();
        let Ok(quote) = source_span(&body, start, end, access.egress) else {
            entry.1 = true;
            continue;
        };
        entry.0.push(json!({
            "id": r.get::<_, String>(1)?,
            "role": r.get::<_, String>(2)?,
            "occurred_at": r.get::<_, String>(3)?,
            "start": start,
            "end": end,
            "text": quote,
        }));
    }
    Ok(grouped)
}

/// Public entry point for batch L2 drilldown (`read_items`).
pub fn read_items(ledger: &Ledger, token: &str, args: &Value) -> Result<Value> {
    ledger.read(|db| read_items_in(db, token, args))
}
