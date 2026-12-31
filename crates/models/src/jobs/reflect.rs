//! Optional dream reflection pass: inspects active non-disputed facts within
//! one privacy partition to surface latent contradictions as reviewable
//! `pending` `dispute` proposals citing verified user evidence from BOTH sides.
//!
//! Never mixes privacy tiers, never touches Secret, never auto-applies, and
//! keeps zero SQLite locks across the model HTTP call.
use super::Job;
use crate::{
    SOURCE_WINDOW,
    drafts::{Counts, verified_citation},
    page::{Page, Source, decode_json_object, preview},
    prompt,
    provider::{Chat, schema},
    providers::{Provider, Router},
    runs::draft_error,
    selection,
    transport::{Call, SUMMARY_BYTES, may_start},
};
use evernook_memory::{MAX_BASIS, draft_codes, effective_facts_sql, quoted_codes};
use evernook_storage::{Ledger, Result, bounded_text, credential_signal};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

const REFLECT_FACTS: usize = 24;
const MAX_CONTRADICTIONS: usize = 8;
const REFLECT_STALE: &str = "reflect_snapshot_stale";

struct FactEntry {
    id: String,
    slot: String,
    body: String,
    evidence_ids: HashSet<String>,
    basis: BTreeSet<String>,
}

struct Snapshot {
    page: Page,
    facts: HashMap<String, FactEntry>,
    order: Vec<String>,
    source_ids_by_fact: HashMap<String, Vec<String>>,
}

fn context_basis(db: &Connection, key: &str) -> Result<BTreeSet<String>> {
    let mut stmt = db.prepare_cached(
        "SELECT evidence FROM refs WHERE memory=?1
         UNION SELECT evidence FROM memory_basis WHERE memory=?1
         UNION SELECT approval FROM memories WHERE id=?1 AND approval IS NOT NULL",
    )?;
    Ok(stmt
        .query_map([key], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn build_request(
    snapshot: &Snapshot,
    limit: usize,
    provider: &Provider,
    structured: bool,
) -> Result<Value> {
    let remote = provider.remote;
    let mut facts_json = Vec::new();
    let mut used_sources = HashSet::new();
    for (idx, fact_id) in snapshot.order.iter().take(limit).enumerate() {
        let fact = &snapshot.facts[fact_id];
        let slot = if remote {
            format!("existing_{idx}")
        } else {
            fact.slot.clone()
        };
        let sids = &snapshot.source_ids_by_fact[fact_id];
        for sid in sids {
            used_sources.insert(sid.as_str());
        }
        facts_json.push(json!({
            "id": fact.id,
            "slot": slot,
            "text": preview(&fact.body, remote, 360)?,
            "source_ids": sids,
        }));
    }
    let mut sources_json = Vec::new();
    for source in &snapshot.page.sources {
        if !used_sources.contains(source.id.as_str()) {
            continue;
        }
        let day = source.local_at.get(..10).unwrap_or("");
        sources_json.push(json!({
            "id": source.id,
            "role": source.role,
            "day": day,
            "text": source.preview(remote)?,
        }));
    }
    let input = json!({"facts": facts_json, "sources": sources_json});
    let system = prompt::reflect(provider.prompt_profile());
    let user = serde_json::to_string(&input)?;
    let schema_val = structured.then(schema::reflection);
    let chat = Chat {
        system: &system,
        user: &user,
        schema: schema_val.as_ref(),
    };
    Ok(provider.protocol().chat().chat_body(provider, &chat))
}

fn prepare(
    ledger: &Ledger,
    job: &Job,
    privacy: i64,
    provider: &Provider,
) -> Result<Option<(Snapshot, Value, usize)>> {
    if !matches!(privacy, 0 | 1) || (provider.remote && privacy != 0) {
        return Ok(None);
    }
    let remote = provider.remote;
    let built = ledger.write(|db| -> Result<Option<(Snapshot, Value, usize)>> {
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
        let sql = format!(
            "SELECT m.id, m.slot, m.body FROM ({}) m
             WHERE m.action NOT IN ('retract', 'dispute') AND revisable
             ORDER BY m.decided DESC, m.seq DESC LIMIT {REFLECT_FACTS}",
            effective_facts_sql()
        );
        let rows: Vec<(String, String, String)> = db
            .prepare(&sql)?
            .query_map(params![privacy, at], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        if rows.len() < 2 {
            return Ok(None);
        }
        let mut ref_stmt = db.prepare_cached(
            "SELECT e.id, e.role, e.body, c.local_at, r.start, e.privacy
             FROM refs r JOIN evidence e ON e.id = r.evidence
             LEFT JOIN evidence_clock c ON c.evidence = e.id
             WHERE r.memory = ?1 AND e.hidden = 0 AND e.privacy = ?2 AND e.role = 'user'
             ORDER BY r.start, r.end LIMIT 2",
        )?;
        let mut facts = HashMap::new();
        let mut order = Vec::new();
        let mut source_ids_by_fact = HashMap::new();
        let mut sources_by_id: HashMap<String, Source> = HashMap::new();
        let mut source_order = Vec::new();
        let mut distinct_slots = HashSet::new();

        for (id, slot, body) in rows {
            if remote && preview(&body, true, 360).is_err() {
                continue;
            }
            let refs: Vec<(String, String, String, String, usize, i64)> = ref_stmt
                .query_map(params![id, privacy], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                        r.get::<_, i64>(4)? as usize,
                        r.get::<_, i64>(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut ev_ids = HashSet::new();
            let mut ordered_ev = Vec::new();
            for (eid, role, ebody, local_at, start, epriv) in refs {
                let len = ebody.chars().count();
                let offset = start.min(len.saturating_sub(SOURCE_WINDOW));
                let candidate = Source {
                    id: eid.clone(),
                    role,
                    text: ebody,
                    local_at,
                    offset,
                    privacy: epriv,
                };
                if candidate.preview(remote).is_err() {
                    continue;
                }
                if !sources_by_id.contains_key(&eid) {
                    source_order.push(eid.clone());
                    sources_by_id.insert(eid.clone(), candidate);
                }
                if ev_ids.insert(eid.clone()) {
                    ordered_ev.push(eid);
                }
            }
            if ordered_ev.is_empty() {
                continue;
            }
            let basis = context_basis(db, &id)?;
            distinct_slots.insert(slot.clone());
            source_ids_by_fact.insert(id.clone(), ordered_ev);
            order.push(id.clone());
            facts.insert(
                id.clone(),
                FactEntry {
                    id,
                    slot,
                    body,
                    evidence_ids: ev_ids,
                    basis,
                },
            );
        }
        if order.len() < 2 || distinct_slots.len() < 2 {
            return Ok(None);
        }
        let end = selection::snapshot_deadline(db, &at, &until, privacy, false)?;
        let sources: Vec<Source> = source_order
            .into_iter()
            .filter_map(|id| sources_by_id.remove(&id))
            .collect();
        let page = Page {
            sources,
            start: Some(at.clone()),
            deadline: Some(end.clone()),
            ..Page::default()
        };
        let mut snapshot = Snapshot {
            page,
            facts,
            order,
            source_ids_by_fact,
        };
        // Fit within SUMMARY_BYTES (64 KiB) while preserving >= 2 facts.
        let mut limit = snapshot.order.len();
        let mut payload = build_request(&snapshot, limit, provider, provider.structured())?;
        while payload.to_string().len() > SUMMARY_BYTES && limit > 2 {
            limit -= 1;
            payload = build_request(&snapshot, limit, provider, provider.structured())?;
        }
        if payload.to_string().len() > SUMMARY_BYTES {
            return Ok(None);
        }
        // Restrict `snapshot` strictly to the `..limit` facts actually sent to
        // the model so validation cannot accept trimmed facts.
        snapshot.order.truncate(limit);
        let kept: HashSet<String> = snapshot.order.iter().cloned().collect();
        snapshot.facts.retain(|id, _| kept.contains(id));
        snapshot
            .source_ids_by_fact
            .retain(|id, _| kept.contains(id));
        let used: HashSet<_> = snapshot.source_ids_by_fact.values().flatten().collect();
        snapshot
            .page
            .sources
            .retain(|source| used.contains(&source.id));
        snapshot.page.facts = snapshot.order.iter().map(|id| json!({"id":id})).collect();
        // Record exposure of reflected facts and raw sources for this run.
        for fact_id in &snapshot.order {
            db.execute(
                "INSERT OR IGNORE INTO run_memories VALUES(?1,'context',?2)",
                params![job.run, fact_id],
            )?;
            for sid in &snapshot.source_ids_by_fact[fact_id] {
                db.execute(
                    "INSERT OR IGNORE INTO run_inputs VALUES(?1,?2)",
                    params![job.run, sid],
                )?;
            }
        }
        let ready = selection::current_time();
        if ready < at || ready >= end {
            // Return Err inside `ledger.write` so SQLite rolls back the
            // `run_memories`/`run_inputs` rows when the deadline crossed.
            return Err(REFLECT_STALE.into());
        }
        Ok(Some((snapshot, payload, limit)))
    });
    match built {
        Ok(value) => Ok(value),
        Err(e) if e.0 == REFLECT_STALE => Ok(None),
        Err(e) => Err(e),
    }
}

fn validate_contradiction(
    item: &Value,
    snapshot: &Snapshot,
    privacy: i64,
    remote: bool,
    existing_slots: &HashSet<(String, String)>,
    used_targets: &mut HashSet<String>,
) -> Result<Value> {
    let target_id = item["target_id"].as_str().ok_or("invalid_draft")?;
    let other_id = item["other_id"].as_str().ok_or("invalid_draft")?;
    if target_id == other_id || used_targets.contains(target_id) {
        return Err("invalid_draft".into());
    }
    let target = snapshot
        .facts
        .get(target_id)
        .ok_or("fact_revision_conflict")?;
    let other = snapshot
        .facts
        .get(other_id)
        .ok_or("fact_revision_conflict")?;
    if target.slot == other.slot {
        return Err("invalid_draft".into());
    }
    if existing_slots.contains(&("fact".into(), target.slot.clone())) {
        return Err("duplicate_slot".into());
    }
    let text = item["text"].as_str().ok_or("invalid_draft")?;
    bounded_text(text, 4096, false)?;
    if credential_signal(text) {
        return Err("sensitive_draft".into());
    }
    let raw_sources = item["sources"]
        .as_array()
        .filter(|s| (2..=12).contains(&s.len()))
        .ok_or("invalid_evidence")?;

    let mut refs = Vec::with_capacity(raw_sources.len());
    let mut cites_target = false;
    let mut cites_other = false;
    let mut missing_codes = draft_codes(text);
    let mut basis: BTreeSet<String> = target.basis.union(&other.basis).cloned().collect();

    for raw in raw_sources {
        let (source, start, end, citation) = verified_citation(&snapshot.page, raw, remote)?;
        if source.role != "user" {
            return Err("fact_user_source_required".into());
        }
        if target.evidence_ids.contains(&source.id) {
            cites_target = true;
        }
        if other.evidence_ids.contains(&source.id) {
            cites_other = true;
        }
        for code in quoted_codes(&source.text, start, end) {
            missing_codes.remove(&code);
        }
        basis.insert(source.id.clone());
        refs.push(citation);
    }
    if !(cites_target && cites_other) {
        return Err("invalid_evidence".into());
    }
    if !missing_codes.is_empty() {
        return Err("unsupported_identifier".into());
    }
    if basis.len() > MAX_BASIS {
        return Err("too_many_model_sources".into());
    }
    used_targets.insert(target.id.clone());
    // Always `kind = "fact"`, `action = "dispute"`, `materialize = false`,
    // `review_required = true`: proposal.rs inserts strictly as `state='pending'`.
    Ok(json!({
        "kind": "fact",
        "slot": target.slot,
        "target": target.id,
        "action": "dispute",
        "text": text,
        "refs": refs,
        "fact_versions": [],
        "review_required": true,
        "privacy": privacy,
        "materialize": false,
        "basis": basis,
    }))
}

/// Execute the optional dream contradiction-reflection pass for one privacy
/// partition. Returns validated `fact` `dispute` drafts (always pending).
pub(crate) fn run(
    ledger: &Ledger,
    router: &Router,
    job: &Job,
    privacy: i64,
    provider: &Provider,
    existing_slots: &HashSet<(String, String)>,
    rejected: &mut Counts,
) -> Result<Vec<Value>> {
    if !provider.reflect || router.revoked() {
        return Ok(Vec::new());
    }
    let Some((snapshot, payload, limit)) = prepare(ledger, job, privacy, provider)? else {
        return Ok(Vec::new());
    };
    let deadline = snapshot.page.deadline.as_deref();
    let verify = || job.still_valid(ledger, &snapshot.page);
    if !may_start(deadline, Some(&verify)) {
        return Ok(Vec::new());
    }
    let response = match router.call(
        provider,
        &Call::chat(provider, &payload, deadline, Some(&verify)),
    ) {
        Ok(resp) => resp,
        Err(failure)
            if provider.structured()
                && failure.rejected()
                && may_start(deadline, Some(&verify)) =>
        {
            let plain = build_request(&snapshot, limit, provider, false)?;
            router.call(
                provider,
                &Call::chat(provider, &plain, deadline, Some(&verify)),
            )?
        }
        Err(failure) => return Err(failure.into()),
    };
    let mut parsed = decode_json_object(provider.protocol(), response)?;
    let items = parsed
        .get_mut("contradictions")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .ok_or("invalid_model_response")?;
    if items.len() > MAX_CONTRADICTIONS || !items.iter().all(Value::is_object) {
        return Err("invalid_model_response".into());
    }
    let mut used_targets = HashSet::new();
    let mut drafts = Vec::new();
    for item in items {
        match validate_contradiction(
            &item,
            &snapshot,
            privacy,
            provider.remote,
            existing_slots,
            &mut used_targets,
        ) {
            Ok(draft) => drafts.push(draft),
            Err(e) => *rejected.entry(draft_error(&e.0).into()).or_default() += 1,
        }
    }
    Ok(drafts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflect_validation_rejects_facts_outside_retained_snapshot() {
        let mut facts = HashMap::new();
        facts.insert(
            "f1".into(),
            FactEntry {
                id: "f1".into(),
                slot: "s1".into(),
                body: "alpha".into(),
                evidence_ids: HashSet::from(["e1".into()]),
                basis: BTreeSet::from(["e1".into()]),
            },
        );
        let snapshot = Snapshot {
            page: Page::default(),
            facts,
            order: vec!["f1".into()],
            source_ids_by_fact: HashMap::new(),
        };
        let mut used = HashSet::new();
        // `f2` was trimmed out of `snapshot.facts` -> must be rejected as conflict.
        let err = validate_contradiction(
            &json!({
                "target_id": "f1",
                "other_id": "f2",
                "text": "conflict",
                "sources": [{"id": "e1", "quote": "alpha"}, {"id": "e2", "quote": "beta"}]
            }),
            &snapshot,
            0,
            false,
            &HashSet::new(),
            &mut used,
        )
        .unwrap_err();
        assert_eq!(err.0, "fact_revision_conflict");
    }
}
