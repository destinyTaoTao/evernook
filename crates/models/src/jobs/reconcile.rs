//! Reconciliation pre-fetch (semantic + entity-graph older fact heads beyond
//! the recent-12 window) and deterministic pre-proposal deduplication
//! (normalized text + high cosine >= 0.95 -> NOOP).
//!
//! All HTTP embedding calls happen strictly outside SQLite transactions so no
//! database lock is ever held across network I/O, and every pre-fetched fact
//! ID is re-verified inside the active WAL snapshot against `effective_facts_sql`.
use super::Job;
use crate::{
    SOURCE_WINDOW,
    drafts::{Counts, normalized_text},
    embeddings::{BATCH, decode_normalized_into, normalize_in_place},
    page::Page,
    providers::{Provider, Router},
    selection,
};
use evernook_memory::{draft_codes, effective_facts_sql, fact_heads, prior_codes, projection};
use evernook_storage::{Ledger, Result, credential_signal, lexical::normalize};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};
use unicode_normalization::UnicodeNormalization;

pub(crate) const SEMANTIC_PREFETCH_FLOOR: f32 = 0.55;
pub(crate) const DEDUP_COSINE_THRESHOLD: f32 = 0.95;
const PREFETCH_LIMIT: usize = 8;
const SCAN_LIMIT: i64 = 1024;
const HEADS: usize = 12;

#[derive(Clone, Debug)]
pub(crate) struct SemanticHit {
    pub id: String,
    pub similarity: f32,
}

/// Deterministic ANN space key matching `vector::Space::new`.
pub(crate) fn space_key(ledger: &Ledger, provider: &Provider, privacy: i64) -> String {
    let identity = json!([
        provider.base_url,
        provider.model,
        provider.remote,
        ledger.identity,
        privacy
    ]);
    format!("ann-{:x}", Sha256::digest(identity.to_string().as_bytes()))
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return f32::NEG_INFINITY;
    }
    a.iter()
        .zip(b)
        .map(|(&x, &y)| f64::from(x) * f64::from(y))
        .sum::<f64>() as f32
}

const PREFETCH_STALE: &str = "prefetch_lease_stale";

/// Pre-fetch semantically related older revisable fact IDs before entering the
/// #335 WAL snapshot transaction. Verifies the active job lease and commits
/// `run_inputs` audit rows for every source included in the query BEFORE any
/// `router.embed` call, returning `(hits, audited_source_ids)`. Degrades
/// gracefully to empty on any failure or when no older fact embeddings exist.
pub(crate) fn prefetch_semantic(
    ledger: &Ledger,
    router: &Router,
    job: &Job,
    privacy: i64,
    ids: &HashSet<String>,
) -> (Vec<SemanticHit>, HashSet<String>) {
    if !matches!(privacy, 0 | 1) || router.revoked() {
        return (Vec::new(), HashSet::new());
    }
    let Some(embed_provider) = router.selected("embedding", privacy, false) else {
        return (Vec::new(), HashSet::new());
    };
    let space = space_key(ledger, embed_provider, privacy);
    // Cheap read-only pre-check so common ledgers (no ANN table or <= 12 facts)
    // never take a write lock.
    let has_candidates = ledger.read(|db| {
        if !db.table_exists(None, "ann_embeddings")? {
            return Ok(false);
        }
        let at = selection::current_time();
        let recent = fact_heads(db, privacy, &at)?;
        if recent.len() < HEADS {
            return Ok(false);
        }
        let boundary = &recent[HEADS - 1];
        let sql = format!(
            "SELECT 1 FROM ({}) m
             JOIN ann_embeddings e ON e.space=?3 AND e.seq=m.seq
             WHERE (m.decided, m.seq) < (?4, ?5)
               AND m.action NOT IN ('retract', 'dispute') AND revisable
             LIMIT 1",
            effective_facts_sql()
        );
        Ok(db.prepare(&sql)?.exists(params![
            privacy,
            at,
            space,
            boundary["decided"].as_str(),
            boundary["seq"].as_i64()
        ])?)
    });
    if !matches!(has_candidates, Ok(true)) {
        return (Vec::new(), HashSet::new());
    }
    // Atomically verify the active job lease and commit `run_inputs` audit rows
    // for every source included in the embedding query BEFORE sending anything.
    let prepared = ledger.write(|db| {
        let held: Option<Option<String>> = db
            .query_row(
                "SELECT lease_until FROM jobs
                 WHERE id=?1 AND lease=?2 AND cutoff=?3 AND finished IS NULL",
                params![job.id, job.lease, job.cutoff],
                |r| r.get(0),
            )
            .optional()?;
        let at = selection::current_time();
        let Some(until) = held.flatten().filter(|end| *end > at) else {
            return Ok(None);
        };
        let recent = fact_heads(db, privacy, &at)?;
        if recent.len() < HEADS {
            return Ok(None);
        }
        let boundary = &recent[HEADS - 1];
        let sql = format!(
            "SELECT m.id, e.vector FROM ({}) m
             JOIN ann_embeddings e ON e.space=?3 AND e.seq=m.seq
             WHERE (m.decided, m.seq) < (?4, ?5)
               AND m.action NOT IN ('retract', 'dispute') AND revisable
             ORDER BY m.decided DESC, m.seq DESC LIMIT {SCAN_LIMIT}",
            effective_facts_sql()
        );
        let mut stmt = db.prepare(&sql)?;
        let candidates = stmt
            .query_map(
                params![
                    privacy,
                    at,
                    space,
                    boundary["decided"].as_str(),
                    boundary["seq"].as_i64()
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if candidates.is_empty() {
            return Ok(None);
        }
        let mut batch = job.sources(db, privacy)?;
        batch.retain(|s| ids.contains(&s.id) && s.role == "user");
        let mut query = String::new();
        let mut included = HashSet::new();
        for source in &batch {
            let Ok(preview) = source.preview(embed_provider.remote) else {
                continue;
            };
            if credential_signal(&preview) {
                continue;
            }
            let before = query.len();
            if !query.is_empty() {
                query.push('\n');
            }
            for ch in preview.chars() {
                if query.len() + ch.len_utf8() > 3072 {
                    break;
                }
                query.push(ch);
            }
            if query.len() > before {
                included.insert(source.id.clone());
            }
            if query.len() >= 3072 {
                break;
            }
        }
        if query.trim().is_empty() || included.is_empty() {
            return Ok(None);
        }
        for sid in &included {
            db.execute(
                "INSERT OR IGNORE INTO run_inputs VALUES(?1,?2)",
                params![job.run, sid],
            )?;
        }
        let ready = selection::current_time();
        if ready < at || ready >= until {
            // Roll back `run_inputs` if the lease expired before commit.
            return Err(PREFETCH_STALE.into());
        }
        batch.retain(|s| included.contains(&s.id));
        let page = Page {
            sources: batch,
            start: Some(at),
            deadline: Some(until),
            ..Page::default()
        };
        Ok(Some((query, candidates, included, page)))
    });
    let Ok(Some((query, candidates, audited, page))) = prepared else {
        return (Vec::new(), HashSet::new());
    };
    let verify = || job.still_valid(ledger, &page);
    if router.revoked() || !verify() {
        // Nothing was sent yet; clean up the pre-send audit rows.
        let _ = ledger.write(|db| {
            for sid in &audited {
                db.execute(
                    "DELETE FROM run_inputs WHERE run=?1 AND evidence=?2",
                    params![job.run, sid],
                )?;
            }
            Ok(())
        });
        return (Vec::new(), HashSet::new());
    }
    let Ok(mut embedded) = router.embed(embed_provider, &[query.as_str()], true, &verify) else {
        return (Vec::new(), audited);
    };
    let Some(mut qvec) = embedded.pop() else {
        return (Vec::new(), audited);
    };
    if normalize_in_place(&mut qvec).is_err() {
        return (Vec::new(), audited);
    }
    let mut buf = Vec::new();
    let mut hits = Vec::new();
    for (id, blob) in candidates {
        if decode_normalized_into(&blob, &mut buf).is_err() {
            continue;
        }
        let sim = dot(&qvec, &buf);
        if sim.is_finite() && sim >= SEMANTIC_PREFETCH_FLOOR {
            hits.push(SemanticHit {
                id,
                similarity: sim,
            });
        }
    }
    hits.sort_by(|a, b| {
        b.similarity
            .total_cmp(&a.similarity)
            .then_with(|| a.id.cmp(&b.id))
    });
    hits.truncate(PREFETCH_LIMIT);
    (hits, audited)
}

/// Re-verify pre-fetched semantic fact IDs inside the active WAL snapshot so
/// hidden, retracted, superseded or wrong-tier facts never enter context.
pub(crate) fn semantic_related(
    db: &Connection,
    hits: &[SemanticHit],
    boundary: &Value,
    at: &str,
    privacy: i64,
) -> Result<Vec<Value>> {
    if hits.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
    let sql = format!(
        "SELECT m.id,m.slot,m.body,m.action,m.privacy FROM ({}) m
         WHERE m.id IN (SELECT value FROM json_each(?3))
           AND (m.decided,m.seq)<(?4,?5)
           AND m.action NOT IN ('retract','dispute') AND revisable",
        effective_facts_sql()
    );
    let mut stmt = db.prepare(&sql)?;
    let mut by_id: HashMap<String, Value> = stmt
        .query_map(
            params![
                privacy,
                at,
                json!(ids).to_string(),
                boundary["decided"].as_str(),
                boundary["seq"].as_i64()
            ],
            |r| {
                let id: String = r.get(0)?;
                Ok((
                    id.clone(),
                    json!({
                        "id": id,
                        "slot": r.get::<_, String>(1)?,
                        "body": r.get::<_, String>(2)?,
                        "action": r.get::<_, String>(3)?,
                        "privacy": r.get::<_, i64>(4)?,
                        "revisable": true
                    }),
                ))
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    let mut ordered = Vec::new();
    for hit in hits {
        if let Some(row) = by_id.remove(&hit.id) {
            ordered.push(row);
        }
    }
    Ok(ordered)
}

/// Extract deterministic surface entity cues (codes, @handles, quoted names,
/// capitalized names/CamelCase, Chinese `X的Y` subjects & short phrases) from
/// user source previews for entity-graph lookup.
fn extract_entity_cues(windows: &[String]) -> Vec<String> {
    static HANDLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[\s,，。！？(（])@([A-Za-z0-9_.-]{2,40})").unwrap());
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"《([^》]{2,40})》|「([^」]{2,40})」|『([^』]{2,40})』|“([^”]{2,40})”|"([^"]{2,40})""#)
            .unwrap()
    });
    static PROPER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(?:[A-Z][a-zA-Z0-9_-]{1,31}(?:[ \t]+[A-Z][a-zA-Z0-9_-]{1,31}){0,3}|[A-Z]{2,12})\b",
        )
        .unwrap()
    });
    static ZH_ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"([\u{4e00}-\u{9fff}A-Za-z0-9_-]{2,16})的([\u{4e00}-\u{9fff}]{1,8})").unwrap()
    });
    static HAN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\u{4e00}-\u{9fff}]{2,12}").unwrap());

    let mut cues = BTreeSet::new();
    for raw in windows {
        let text: String = raw.nfkc().collect();
        for code in prior_codes(&text) {
            cues.insert(code.to_ascii_lowercase());
        }
        for cap in HANDLE.captures_iter(&text) {
            if let Some(m) = cap.get(1) {
                let s = m.as_str().to_ascii_lowercase();
                cues.insert(format!("@{s}"));
                cues.insert(s);
            }
        }
        for cap in QUOTED.captures_iter(&text) {
            for i in 1..=5 {
                if let Some(m) = cap.get(i) {
                    cues.insert(normalize(m.as_str().trim()));
                }
            }
        }
        for m in PROPER.find_iter(&text) {
            let s = m.as_str().trim();
            if s.len() >= 2 && !matches!(s, "The" | "This" | "That" | "When" | "What" | "Where") {
                cues.insert(s.to_ascii_lowercase());
            }
        }
        for cap in ZH_ATTR.captures_iter(&text) {
            if let Some(subj) = cap.get(1) {
                cues.insert(normalize(subj.as_str()));
            }
        }
        for m in HAN.find_iter(&text) {
            let s = normalize(m.as_str());
            if (2..=10).contains(&s.chars().count()) {
                cues.insert(s);
            }
        }
    }
    cues.into_iter().take(48).collect()
}

/// Look up older revisable fact heads linked via the rebuildable entity graph
/// (`entities` / `entity_aliases` / `entity_mentions` / `entity_edges`),
/// strictly within the same `privacy` partition and current WAL snapshot.
/// Returns `(recent_matched_ids, older_fact_rows)`.
pub(crate) fn entity_related(
    db: &Connection,
    page: &Page,
    boundary: &Value,
    remote: bool,
    at: &str,
    privacy: i64,
) -> Result<(HashSet<String>, Vec<Value>)> {
    if !db.table_exists(None, "entities")? || !db.table_exists(None, "entity_mentions")? {
        return Ok(Default::default());
    }
    let mut windows = Vec::new();
    for item in page.sources.iter().filter(|s| s.role == "user") {
        let Ok(text) = item.preview(remote) else {
            return Ok(Default::default());
        };
        windows.push(text.chars().take(SOURCE_WINDOW).collect());
    }
    let cues = extract_entity_cues(&windows);
    if cues.is_empty() {
        return Ok(Default::default());
    }
    let cues_json = json!(cues).to_string();
    let visible = projection(db)?;
    let canonical_sql = format!(
        "{visible} SELECT DISTINCT e.id FROM entities e
         JOIN entity_mentions em ON em.entity=e.id
         JOIN visible v ON v.id=em.memory AND v.privacy=?1
         WHERE e.privacy=?1 AND lower(e.canonical) IN (SELECT value FROM json_each(?4))
         LIMIT 24"
    );
    let mut entity_ids: BTreeSet<String> = db
        .prepare(&canonical_sql)?
        .query_map(params![privacy, at, None::<&str>, cues_json], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if db.table_exists(None, "entity_aliases")? {
        let alias_sql = format!(
            "{visible} SELECT DISTINCT e.id FROM entity_aliases a
             JOIN entities e ON e.id=a.entity
             JOIN visible v ON v.id=a.memory AND v.privacy=?1
             WHERE e.privacy=?1 AND lower(a.alias) IN (SELECT value FROM json_each(?4))
             LIMIT 24"
        );
        let alias_hits: Vec<String> = db
            .prepare(&alias_sql)?
            .query_map(params![privacy, at, None::<&str>, cues_json], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        entity_ids.extend(alias_hits);
    }
    if entity_ids.is_empty() {
        return Ok(Default::default());
    }
    if db.table_exists(None, "entity_edges")? {
        let seed_json = json!(entity_ids).to_string();
        let edge_sql = format!(
            "{visible} SELECT DISTINCT CASE WHEN ee.src IN (SELECT value FROM json_each(?4)) THEN ee.dst ELSE ee.src END
             FROM entity_edges ee
             JOIN visible v ON v.id=ee.memory AND v.privacy=?1
             WHERE ee.privacy=?1
               AND (ee.valid_from IS NULL OR ee.valid_from<=?2)
               AND (ee.invalid_at IS NULL OR ee.invalid_at>?2)
               AND (ee.known_at IS NULL OR ee.known_at<=?2)
               AND (ee.src IN (SELECT value FROM json_each(?4)) OR ee.dst IN (SELECT value FROM json_each(?4)))
             LIMIT 24"
        );
        let neighbors: Vec<String> = db
            .prepare(&edge_sql)?
            .query_map(params![privacy, at, None::<&str>, seed_json], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        entity_ids.extend(neighbors);
    }
    let entities_json = json!(entity_ids).to_string();
    // Protect recent facts that share matched entities from eviction.
    let recent_ids: Vec<&str> = page.facts.iter().filter_map(|f| f["id"].as_str()).collect();
    let matched_recent: HashSet<String> = if recent_ids.is_empty() {
        HashSet::new()
    } else {
        db.prepare_cached(
            "SELECT DISTINCT em.memory FROM entity_mentions em
             WHERE em.entity IN (SELECT value FROM json_each(?1))
               AND em.memory IN (SELECT value FROM json_each(?2))",
        )?
        .query_map(params![entities_json, json!(recent_ids).to_string()], |r| {
            r.get(0)
        })?
        .collect::<rusqlite::Result<_>>()?
    };

    let sql = format!(
        "SELECT m.id,m.slot,m.body,m.action,m.privacy,count(DISTINCT em.entity) AS hits
         FROM ({}) m JOIN entity_mentions em ON em.memory=m.id
         WHERE em.entity IN (SELECT value FROM json_each(?3))
           AND (m.decided,m.seq)<(?4,?5)
           AND m.action NOT IN ('retract','dispute') AND revisable
         GROUP BY m.id
         ORDER BY hits DESC, m.decided DESC, m.seq DESC
         LIMIT 16",
        effective_facts_sql()
    );
    let rows = db
        .prepare(&sql)?
        .query_map(
            params![
                privacy,
                at,
                entities_json,
                boundary["decided"].as_str(),
                boundary["seq"].as_i64()
            ],
            |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "slot": r.get::<_, String>(1)?,
                    "body": r.get::<_, String>(2)?,
                    "action": r.get::<_, String>(3)?,
                    "privacy": r.get::<_, i64>(4)?,
                    "revisable": true
                }))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((matched_recent, rows))
}

/// Embedding proximity is unreliable for quantities, dates, symbols and
/// polarity. Keep such statements for exact comparison or human review.
fn semantic_candidate(text: &str) -> bool {
    static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)[\p{N}\p{S}\p{P}零〇一二两三四五六七八九十百千万亿年月日周星期昨明早晚时分秒不没无非否未别勿莫禁拒停取消反错]",
            r"|\b(?:no|not|never|neither|nor|without|cannot|avoid|stop|cancel|deny|reject|false|off|",
            r"today|yesterday|tomorrow|morning|evening|night|monday|tuesday|wednesday|thursday|friday|saturday|sunday|",
            r"january|february|march|april|may|june|july|august|september|october|november|december)\b"
        )).unwrap()
    });
    let text = text.trim().trim_end_matches(['。', '.']);
    !text.is_empty() && !SENSITIVE.is_match(text)
}

/// Only ordinary new assertions are eligible for semantic dedup. Never
/// reject an explicit change or correction just because it resembles its target.
pub(crate) fn dedup_semantic(
    ledger: &Ledger,
    router: &Router,
    job: &Job,
    privacy: i64,
    drafts: &mut Vec<Value>,
    page: &Page,
    rejected: &mut Counts,
) {
    if !matches!(privacy, 0 | 1) || drafts.is_empty() || router.revoked() {
        return;
    }
    let Some(embed_provider) = router.selected("embedding", privacy, false) else {
        return;
    };
    let candidate_indices: Vec<usize> = drafts
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            d["kind"] == "fact"
                && d["action"] == "assert"
                && d["valid_at"].is_null()
                && d["expires_at"].is_null()
                && d["text"]
                    .as_str()
                    .is_some_and(|t| semantic_candidate(t) && !credential_signal(t))
        })
        .map(|(i, _)| i)
        .collect();
    if candidate_indices.is_empty() || !job.still_valid(ledger, page) {
        return;
    }
    let space = space_key(ledger, embed_provider, privacy);
    let at = selection::current_time();
    let existing = ledger.read(|db| {
        if !db.table_exists(None, "ann_embeddings")? {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT m.body, e.vector FROM ({}) m
             JOIN ann_embeddings e ON e.space=?3 AND e.seq=m.seq
             WHERE m.action NOT IN ('retract', 'dispute') AND m.expires IS NULL
             ORDER BY m.decided DESC, m.seq DESC LIMIT {SCAN_LIMIT}",
            effective_facts_sql()
        );
        let mut stmt = db.prepare(&sql)?;
        Ok(stmt
            .query_map(params![privacy, at, space], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    });
    let Ok(existing) = existing else {
        return;
    };
    if existing.is_empty() {
        return;
    }
    let mut cached = Vec::with_capacity(existing.len());
    for (body, blob) in existing {
        let mut vec = Vec::new();
        if semantic_candidate(&body) && decode_normalized_into(&blob, &mut vec).is_ok() {
            cached.push(vec);
        }
    }
    if cached.is_empty() {
        return;
    }

    let mut drop_indices = HashSet::new();
    for chunk in candidate_indices.chunks(BATCH) {
        if router.revoked() || !job.still_valid(ledger, page) {
            break;
        }
        let texts: Vec<&str> = chunk
            .iter()
            .filter_map(|&idx| drafts[idx]["text"].as_str())
            .collect();
        if texts.len() != chunk.len() {
            continue;
        }
        let Ok(vectors) = router.embed(embed_provider, &texts, false, &|| {
            job.still_valid(ledger, page)
        }) else {
            return;
        };
        for (&idx, mut dvec) in chunk.iter().zip(vectors) {
            if normalize_in_place(&mut dvec).is_err() {
                continue;
            }
            if cached
                .iter()
                .any(|evec| dot(&dvec, evec) >= DEDUP_COSINE_THRESHOLD)
            {
                drop_indices.insert(idx);
                *rejected.entry("duplicate_fact".into()).or_default() += 1;
            }
        }
    }
    if !drop_indices.is_empty() {
        let mut kept = Vec::with_capacity(drafts.len() - drop_indices.len());
        for (idx, draft) in drafts.drain(..).enumerate() {
            if !drop_indices.contains(&idx) {
                kept.push(draft);
            }
        }
        *drafts = kept;
    }
}

/// Compare with conservative spacing and full-stop normalization.
pub(crate) fn same_fact_text(a: &str, b: &str) -> bool {
    let na = normalized_text(a);
    !na.is_empty() && na == normalized_text(b) && draft_codes(a) == draft_codes(b)
}

/// Check normalized-text duplicates against active non-disputed facts (for
/// `assert`) and pending disputes (for `dispute`) inside the publish tx.
pub(crate) fn publish_dedup(
    db: &Connection,
    draft: &Value,
    at: &str,
    seen_asserts: &mut HashSet<(i64, String, Vec<String>)>,
) -> Result<Option<&'static str>> {
    if draft["kind"] != "fact" {
        return Ok(None);
    }
    let tier = draft["privacy"].as_i64().ok_or("invalid_privacy")?;
    let action = draft["action"].as_str().unwrap_or("assert");
    if action == "dispute" {
        let Some(target) = draft["target"].as_str() else {
            return Ok(None);
        };
        let exists = db
            .prepare_cached(
                "SELECT 1 FROM memories
                 WHERE kind='fact' AND action='dispute' AND target=?1 AND state='pending'",
            )?
            .exists([target])?;
        return Ok(exists.then_some("duplicate_fact_revision"));
    }
    if action != "assert" || !draft["valid_at"].is_null() || !draft["expires_at"].is_null() {
        return Ok(None);
    }
    let text = draft["text"].as_str().ok_or("invalid_draft")?;
    let norm = normalized_text(text);
    if norm.is_empty() {
        return Ok(None);
    }
    let mut codes: Vec<String> = draft_codes(text).into_iter().collect();
    codes.sort();
    let key = (tier, norm.clone(), codes);
    if seen_asserts.contains(&key) {
        return Ok(Some("duplicate_fact"));
    }
    let sql = format!(
        "SELECT m.body FROM ({}) m
         WHERE m.action NOT IN ('retract', 'dispute') AND m.expires IS NULL
         ORDER BY m.decided DESC, m.seq DESC LIMIT {SCAN_LIMIT}",
        effective_facts_sql()
    );
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params![tier, at])?;
    while let Some(row) = rows.next()? {
        let existing: String = row.get(0)?;
        if same_fact_text(text, &existing) {
            return Ok(Some("duplicate_fact"));
        }
    }
    seen_asserts.insert(key);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_fact_comparison_folds_punctuation_but_protects_codes() {
        assert!(same_fact_text("我平时用 Neovim。", "我平时用neovim"));
        assert!(same_fact_text("Crate CR-745 in B.", "crate CR-745 in b"));
        assert!(!same_fact_text("Crate CR-745 in B", "Crate CR-746 in B"));
        assert!(!same_fact_text("木盒编号是 AB-241", "木盒编号是 ab-241"));
        assert!(!same_fact_text("   ", "   "));
        for (a, b) in [
            ("预算为1.5万元", "预算为15万元"),
            ("温度为-5度", "温度为5度"),
            ("到访日期为1/12", "到访日期为11/2"),
            ("时间为1:23", "时间为12:3"),
            ("use C#", "use C"),
            ("not available", "notavailable"),
        ] {
            assert!(!same_fact_text(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn semantic_comparison_excludes_polarity_dates_and_quantities() {
        for text in [
            "不是东门",
            "没有预约",
            "到访时间为周五",
            "用 C#",
            "使用 50%",
            "no access",
            "Do not notify",
            "next Friday",
        ] {
            assert!(!semantic_candidate(text), "{text}");
        }
    }

    #[test]
    fn entity_cue_extractor_finds_codes_handles_quotes_and_subjects() {
        let cues = extract_entity_cues(&[
            "请更新 @alice 在《星图计划》中的工单 CR-745，Neovim的配置也变了".into(),
        ]);
        assert!(cues.iter().any(|c| c == "cr-745"));
        assert!(cues.iter().any(|c| c == "@alice"));
        assert!(cues.iter().any(|c| c == "星图计划"));
        assert!(cues.iter().any(|c| c == "neovim"));
    }
}
