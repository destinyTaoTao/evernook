//! Batch form of the visibility rules. Bind ?1 to the privacy ceiling,
//! ?2 to the read instant and ?3 to the optional excluded evidence ID.
//! Classify before counting, searching, ranking or taking a page.
use crate::{
    admission::explicit_action,
    arguments::ceiling,
    citations::{CONTROLS, LITERAL, catalog_supports, prior_join},
    record::{Record, SUMMARIES, rows},
    visibility::{CONFLICT, EFFECTIVE, LATEST, SOURCE_VISIBLE, Scope},
};
use chrono::{DateTime, Duration, SecondsFormat};
use evernook_storage::{Result, turn_partner_source};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

const ACTION_VISIBLE:&str="(m.kind NOT IN ('active','care') OR (
    (m.state<>'active' OR m.approval IS NOT NULL OR
      (m.action='assert' AND catalog_explicit_action(m.body)
       AND 1=(SELECT count(*) FROM refs r WHERE r.memory=m.id)
       AND EXISTS (SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence WHERE r.memory=m.id
                   AND e.role='user' AND e.body=m.body AND r.start=0 AND r.end=length(e.body))))
    AND NOT EXISTS (SELECT 1 FROM action_facts d WHERE d.item=m.id AND d.fact NOT IN (SELECT id FROM usable))))";

const INCLUDE:&str="(?3 IS NULL OR (m.approval IS NOT ?3 AND NOT EXISTS (
    SELECT 1 FROM refs WHERE memory=m.id AND evidence=?3
    UNION ALL SELECT 1 FROM memory_basis WHERE memory=m.id AND evidence=?3
    UNION ALL SELECT 1 FROM action_facts d JOIN refs r ON r.memory=d.fact WHERE d.item=m.id AND r.evidence=?3
    UNION ALL SELECT 1 FROM action_facts d JOIN memory_basis b ON b.memory=d.fact WHERE d.item=m.id AND b.evidence=?3
    UNION ALL SELECT 1 FROM action_facts d JOIN memories f ON f.id=d.fact WHERE d.item=m.id AND f.approval=?3)))";

fn build_projection_with(fact_valid_param: &str) -> String {
    let effective = format!(
        "WITH candidates AS (
        SELECT f.id,f.slot,f.action,f.valid,f.decided,f.seq,f.target FROM memories f
        WHERE f.kind='fact' AND f.state='active' AND f.decided<=?2 AND f.seq>coalesce((
          SELECT max(cutoff) FROM fact_blocks WHERE slot=f.slot AND valid<={fact_valid_param} AND known<=?2),0)),
      ranked AS (
        SELECT id,row_number() OVER (PARTITION BY slot ORDER BY valid DESC,decided DESC,seq DESC) AS rank
        FROM candidates WHERE valid<={fact_valid_param} AND id NOT IN (
          SELECT target FROM candidates WHERE action='correct' AND target IS NOT NULL)),
      effective AS (SELECT id FROM ranked WHERE rank=1)"
    );
    // Select across all privacy levels before filtering. A later private or
    // hidden version can displace a public version without exposing its ID.
    let version = if fact_valid_param == "?2" {
        format!(
            "CASE WHEN m.state='archived' THEN 'historical' WHEN m.state!='active' THEN m.state
        WHEN m.body='' OR m.action IN ('close','retract','dispute') OR m.valid>?2 OR m.expires<=?2 THEN 'historical'
        WHEN m.kind='fact' THEN CASE WHEN m.id IN (SELECT id FROM effective) THEN 'current' ELSE 'historical' END
        WHEN NOT ({LATEST}) OR (m.kind='user' AND EXISTS ({CONFLICT})) THEN 'historical' ELSE 'current' END"
        )
    } else {
        format!(
            "CASE WHEN m.state='archived' THEN 'historical' WHEN m.state!='active' THEN m.state
        WHEN m.body='' OR m.action IN ('close','retract','dispute') THEN 'historical'
        WHEN m.kind='fact' THEN CASE WHEN m.valid>{fact_valid_param} OR m.expires<={fact_valid_param} THEN 'historical'
            WHEN m.id IN (SELECT id FROM effective) THEN 'current' ELSE 'historical' END
        WHEN m.valid>?2 OR m.expires<=?2 OR NOT ({LATEST}) OR (m.kind='user' AND EXISTS ({CONFLICT})) THEN 'historical' ELSE 'current' END"
        )
    };
    let allowed = format!("({SOURCE_VISIBLE}) AND {ACTION_VISIBLE} AND {INCLUDE}");
    let live = format!("({version})='current' AND {allowed}");
    // Group only sources capable of retiring a visible summary. The scalar
    // callback receives every controlling span together and never issues SQL.
    format!(
        "{effective},
      usable AS (
        SELECT m.id FROM memories m JOIN effective f ON f.id=m.id
        WHERE m.action NOT IN ('retract','dispute') AND (m.expires IS NULL OR m.expires>{fact_valid_param})
        AND ({SOURCE_VISIBLE})),
      restricted AS (
        SELECT DISTINCT r.evidence FROM memories m CROSS JOIN refs r ON r.memory=m.id
        WHERE m.privacy<=?1 AND {CONTROLS}
          AND (EXISTS (SELECT 1 FROM refs linked JOIN memories s ON s.id=linked.memory
            WHERE linked.evidence=r.evidence AND s.kind IN ('episode','experience','insight')
              AND s.state='active' AND s.privacy<=?1)
          OR EXISTS (SELECT 1 FROM evidence u WHERE u.id=r.evidence AND u.role='user'
                     AND u.privacy<=?1 AND u.source GLOB 'turn.*.user'))
          AND (({live}) IS NOT TRUE OR (m.kind IN ('fact','user') AND m.base IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM evidence e WHERE e.id=r.evidence
                AND r.start=0 AND r.end=length(m.body) AND m.body=e.body)))),
      controls AS (
        SELECT r.evidence,json_group_array(json_array(r.start,r.end,
            CASE WHEN {live} THEN 1 ELSE 0 END,
            CASE WHEN m.kind IN ('fact','user') AND m.base IS NOT NULL THEN m.body END,prior.body,
            CASE WHEN m.kind IN ('episode','experience','insight') THEN m.body END,m.id)) AS spans
        FROM restricted CROSS JOIN refs r ON r.evidence=restricted.evidence
        CROSS JOIN memories m ON m.id=r.memory {}
        WHERE m.privacy<=?1 AND (({CONTROLS}) OR ({LITERAL}))
        GROUP BY r.evidence),
      unsupported AS MATERIALIZED (
        SELECT r.memory FROM controls c CROSS JOIN evidence e ON e.id=c.evidence
        LEFT JOIN evidence a ON e.role='user' AND a.role='assistant' AND a.hidden=0 AND a.privacy=e.privacy
          AND a.entry=e.entry AND a.session=e.session AND a.branch=e.branch
          AND a.source=catalog_turn_partner(e.source,e.role)
          AND NOT EXISTS (SELECT 1 FROM approval_intents WHERE evidence IN (e.id,a.id))
        CROSS JOIN refs r ON r.evidence IN (c.evidence,a.id)
        CROSS JOIN memories s ON s.id=r.memory
        WHERE s.kind IN ('episode','experience','insight') AND s.state='active'
          AND s.privacy<=?1 AND e.privacy<=?1 AND CASE
            WHEN e.hidden THEN r.evidence=a.id
            WHEN r.evidence=a.id THEN NOT catalog_supports(e.body,c.spans,NULL,NULL)
            ELSE NOT catalog_supports(e.body,c.spans,r.start,r.end) END),
      classified AS NOT MATERIALIZED (
        SELECT m.*,t.topic,CASE WHEN m.state='active' AND m.kind IN ('episode','experience','insight')
            AND m.id IN (SELECT memory FROM unsupported) THEN 'historical' ELSE ({version}) END AS status
        FROM memories m JOIN memory_topics t ON t.memory=m.id WHERE {allowed}),
      visible AS NOT MATERIALIZED (
        SELECT * FROM classified WHERE state='active' AND status='current') ",
        prior_join()
    )
}

fn build_projection() -> String {
    build_projection_with("?2")
}

fn build_projection_as_of() -> String {
    build_projection_with("?4")
}

fn build_non_summary_projection() -> String {
    let version = format!(
        "CASE WHEN m.state='archived' THEN 'historical' WHEN m.state!='active' THEN m.state
        WHEN m.body='' OR m.action IN ('close','retract','dispute') OR m.valid>?2 OR m.expires<=?2 THEN 'historical'
        WHEN m.kind='fact' THEN CASE WHEN m.id IN (SELECT id FROM effective) THEN 'current' ELSE 'historical' END
        WHEN NOT ({LATEST}) OR (m.kind='user' AND EXISTS ({CONFLICT})) THEN 'historical' ELSE 'current' END"
    );
    let allowed = format!("({SOURCE_VISIBLE}) AND {ACTION_VISIBLE} AND {INCLUDE}");
    format!(
        "{EFFECTIVE},
      usable AS (
        SELECT m.id FROM memories m JOIN effective f ON f.id=m.id
        WHERE m.action NOT IN ('retract','dispute') AND (m.expires IS NULL OR m.expires>?2)
        AND ({SOURCE_VISIBLE})),
      classified AS NOT MATERIALIZED (
        SELECT m.*,t.topic,({version}) AS status
        FROM memories m JOIN memory_topics t ON t.memory=m.id WHERE {allowed}),
      visible AS NOT MATERIALIZED (
        SELECT * FROM classified WHERE state='active' AND status='current') "
    )
}

fn build_user_projection() -> String {
    format!(
        "WITH visible AS NOT MATERIALIZED (
        SELECT m.*,t.topic,'current' AS status
        FROM memories m JOIN memory_topics t ON t.memory=m.id
        WHERE m.kind='user' AND m.state='active'
          AND m.body<>'' AND m.action NOT IN ('close','retract','dispute')
          AND m.valid<=?2 AND (m.expires IS NULL OR m.expires>?2)
          AND ({LATEST}) AND NOT EXISTS ({CONFLICT})
          AND ({SOURCE_VISIBLE}) AND {INCLUDE}) "
    )
}

fn register_explicit_action(db: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_DIRECTONLY;
    db.create_scalar_function("catalog_explicit_action", 1, flags, |ctx| {
        Ok(explicit_action(&ctx.get::<String>(0)?))
    })?;
    Ok(())
}

/// Lightweight projection prefix for queries over non-summary kinds
/// (`soul`, `user`, `active`, `care`, `fact`). Omits the materialized
/// summary citation CTE (`restricted` / `controls` / `unsupported`).
pub(crate) fn non_summary_projection(db: &Connection) -> Result<&'static str> {
    static SQL: LazyLock<String> = LazyLock::new(build_non_summary_projection);
    register_explicit_action(db)?;
    Ok(&SQL)
}

/// Lightweight projection prefix for queries restricted strictly to `kind='user'`.
pub(crate) fn user_projection() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(build_user_projection);
    &SQL
}

fn register_projection_functions(db: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_DIRECTONLY;
    register_explicit_action(db)?;
    db.create_scalar_function("catalog_turn_partner", 2, flags, |ctx| {
        Ok(turn_partner_source(
            &ctx.get::<String>(0)?,
            &ctx.get::<String>(1)?,
        ))
    })?;
    db.create_scalar_function("catalog_supports", 4, flags, |ctx| {
        let span = ctx
            .get::<Option<u32>>(2)?
            .zip(ctx.get::<Option<u32>>(3)?)
            .map(|(start, end)| (start as usize, end as usize));
        Ok(catalog_supports(
            &ctx.get::<String>(0)?,
            &ctx.get::<String>(1)?,
            span,
        ))
    })?;
    Ok(())
}

/// SQL prefix for trusted local queries. After binding the privacy ceiling
/// (?1), UTC instant (?2) and optional excluded evidence (?3), append a SELECT
/// over "visible" for eligible current rows or "classified" for history.
/// Call before opening cursors because this installs SQLite scalar functions.
pub fn projection(db: &Connection) -> Result<&'static str> {
    static SQL: LazyLock<String> = LazyLock::new(build_projection);
    register_projection_functions(db)?;
    Ok(&SQL)
}

/// Bi-temporal projection prefix where fact validity is resolved at `?4`
/// (`scope.fact_valid_at`) while knowledge cutoff and non-fact visibility use `?2` (`scope.at`).
pub(crate) fn projection_as_of(db: &Connection) -> Result<&'static str> {
    static SQL: LazyLock<String> = LazyLock::new(build_projection_as_of);
    register_projection_functions(db)?;
    Ok(&SQL)
}

const MAX_CACHED_LEDGERS: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct SnapshotKey {
    pub identity: String,
    pub generation: Vec<u8>,
    pub tier: i64,
    pub change_seq: i64,
    pub fact_block_seq: i64,
    pub memory_block_seq: i64,
    pub next_time_boundary: Option<String>,
}

#[derive(Clone, Eq, PartialEq, Hash)]
struct LedgerTierKey {
    identity: String,
    generation: Vec<u8>,
    tier: i64,
}

struct CachedProjection {
    change_seq: i64,
    fact_block_seq: i64,
    memory_block_seq: i64,
    next_time_boundary: Option<String>,
    recent: Option<HashMap<String, Vec<Record>>>,
    topic_summary: Option<Vec<Value>>,
    topic_preview_local: Option<Vec<Value>>,
    topic_preview_egress: Option<Vec<Value>>,
    stamp: u64,
}

#[derive(Default)]
struct ReadCache {
    tick: u64,
    entries: HashMap<LedgerTierKey, CachedProjection>,
}

impl ReadCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn matches(entry: &CachedProjection, key: &SnapshotKey) -> bool {
        entry.change_seq == key.change_seq
            && entry.fact_block_seq == key.fact_block_seq
            && entry.memory_block_seq == key.memory_block_seq
            && entry.next_time_boundary == key.next_time_boundary
    }

    fn sweep_stale_for_ledger(&mut self, key: &SnapshotKey) {
        self.entries.retain(|k, entry| {
            if k.identity != key.identity {
                return true;
            }
            if k.generation != key.generation {
                return false;
            }
            if k.tier == key.tier {
                return true;
            }
            entry.change_seq >= key.change_seq
                && entry.fact_block_seq >= key.fact_block_seq
                && entry.memory_block_seq >= key.memory_block_seq
        });
    }

    fn slot_mut(&mut self, key: &SnapshotKey) -> Option<&mut CachedProjection> {
        let stamp = self.next_tick();
        self.sweep_stale_for_ledger(key);
        let outer = LedgerTierKey {
            identity: key.identity.clone(),
            generation: key.generation.clone(),
            tier: key.tier,
        };
        if let Some(existing) = self.entries.get_mut(&outer) {
            if existing.change_seq > key.change_seq {
                return None;
            }
            if !Self::matches(existing, key) {
                *existing = CachedProjection {
                    change_seq: key.change_seq,
                    fact_block_seq: key.fact_block_seq,
                    memory_block_seq: key.memory_block_seq,
                    next_time_boundary: key.next_time_boundary.clone(),
                    recent: None,
                    topic_summary: None,
                    topic_preview_local: None,
                    topic_preview_egress: None,
                    stamp,
                };
            } else {
                existing.stamp = stamp;
            }
            return self.entries.get_mut(&outer);
        }
        if self.entries.len() >= MAX_CACHED_LEDGERS
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.stamp)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            outer.clone(),
            CachedProjection {
                change_seq: key.change_seq,
                fact_block_seq: key.fact_block_seq,
                memory_block_seq: key.memory_block_seq,
                next_time_boundary: key.next_time_boundary.clone(),
                recent: None,
                topic_summary: None,
                topic_preview_local: None,
                topic_preview_egress: None,
                stamp,
            },
        );
        self.entries.get_mut(&outer)
    }
}

static READ_CACHE: LazyLock<Mutex<ReadCache>> = LazyLock::new(Mutex::default);

/// Evict all cached projection entries (across every privacy tier and
/// generation) for `identity` from the process-global read cache. Call after
/// purge or maintenance so withdrawn/purged plaintext does not linger in RAM.
pub fn invalidate_read_cache(identity: &str) {
    let mut cache = READ_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.entries.retain(|k, _| k.identity != identity);
}

#[cfg(test)]
pub(crate) static RECENT_COMPUTES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static TOPIC_INDEX_COMPUTES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Compute the cache snapshot key for query-independent projections when
/// `exclude_evidence` is empty and no point-in-time `as_of` override is active.
/// Bypasses caching if `scope.at` predates the newest recorded memory or
/// evidence (e.g. historical queries or clock rollback).
pub(crate) fn compute_snapshot_key(scope: &Scope<'_>) -> Result<Option<SnapshotKey>> {
    if scope.exclude.is_some() || scope.fact_valid_at != scope.at {
        return Ok(None);
    }
    let mut stmt = scope.db.prepare_cached(
        "SELECT
          (SELECT identity FROM ledger),
          (SELECT key FROM catalog_generation),
          coalesce((SELECT max(seq) FROM catalog_changes WHERE ceiling=?1), 0),
          coalesce((SELECT max(rowid) FROM fact_blocks), 0),
          coalesce((SELECT max(rowid) FROM memory_blocks), 0),
          coalesce((SELECT known FROM memories ORDER BY known DESC LIMIT 1), ''),
          coalesce((SELECT recorded FROM evidence ORDER BY recorded DESC LIMIT 1), ''),
          (SELECT min(ts) FROM (
            SELECT min(valid) AS ts FROM memories
              WHERE state='active' AND valid>decided AND privacy=0 AND valid>?2
            UNION ALL
            SELECT min(valid) FROM memories
              WHERE state='active' AND valid>decided AND privacy=1 AND valid>?2
            UNION ALL
            SELECT min(expires) FROM memories
              WHERE state='active' AND expires>decided AND privacy=0 AND expires>?2
            UNION ALL
            SELECT min(expires) FROM memories
              WHERE state='active' AND expires>decided AND privacy=1 AND expires>?2
            UNION ALL
            SELECT min(valid) FROM fact_blocks
              WHERE valid>known AND valid>?2
            UNION ALL
            SELECT min(valid) FROM memories
              WHERE kind='user' AND state='pending' AND base IS NOT NULL
                AND privacy<=?1 AND valid>known AND valid>?2
            UNION ALL
            SELECT min(expires) FROM memories
              WHERE kind='user' AND state='pending' AND base IS NOT NULL
                AND privacy<=?1 AND expires>known AND expires>?2
          ))",
    )?;
    let (
        identity,
        generation,
        change_seq,
        fact_block_seq,
        memory_block_seq,
        max_known,
        max_recorded,
        next_time_boundary,
    ): (
        String,
        Vec<u8>,
        i64,
        i64,
        i64,
        String,
        String,
        Option<String>,
    ) = stmt.query_row((scope.ceiling, scope.at), |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
        ))
    })?;
    if scope.at < max_known.as_str() || scope.at < max_recorded.as_str() {
        return Ok(None);
    }
    Ok(Some(SnapshotKey {
        identity,
        generation,
        tier: scope.ceiling,
        change_seq,
        fact_block_seq,
        memory_block_seq,
        next_time_boundary,
    }))
}

pub(crate) fn cached_recent(
    scope: &Scope<'_>,
    compute: impl FnOnce() -> Result<HashMap<String, Vec<Record>>>,
) -> Result<HashMap<String, Vec<Record>>> {
    let Some(key) = scope.snapshot_key()? else {
        #[cfg(test)]
        RECENT_COMPUTES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return compute();
    };
    let outer = LedgerTierKey {
        identity: key.identity.clone(),
        generation: key.generation.clone(),
        tier: key.tier,
    };
    {
        let mut cache = READ_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let stamp = cache.next_tick();
        if let Some(entry) = cache.entries.get_mut(&outer)
            && ReadCache::matches(entry, &key)
            && let Some(recent) = &entry.recent
        {
            entry.stamp = stamp;
            return Ok(recent.clone());
        }
    }
    #[cfg(test)]
    RECENT_COMPUTES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let computed = compute()?;
    let mut cache = READ_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(slot) = cache.slot_mut(&key) {
        slot.recent = Some(computed.clone());
    }
    Ok(computed)
}

pub(crate) fn cached_topic_index(
    scope: &Scope<'_>,
    preview: bool,
    egress: bool,
    compute: impl FnOnce() -> Result<Vec<Value>>,
) -> Result<Vec<Value>> {
    let Some(key) = scope.snapshot_key()? else {
        #[cfg(test)]
        TOPIC_INDEX_COMPUTES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return compute();
    };
    let outer = LedgerTierKey {
        identity: key.identity.clone(),
        generation: key.generation.clone(),
        tier: key.tier,
    };
    {
        let mut cache = READ_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let stamp = cache.next_tick();
        if let Some(entry) = cache.entries.get_mut(&outer)
            && ReadCache::matches(entry, &key)
        {
            let hit = match (preview, egress) {
                (false, _) => entry.topic_summary.as_ref(),
                (true, false) => entry.topic_preview_local.as_ref(),
                (true, true) => entry.topic_preview_egress.as_ref(),
            };
            if let Some(rows) = hit {
                let cloned = rows.clone();
                entry.stamp = stamp;
                return Ok(cloned);
            }
        }
    }
    #[cfg(test)]
    TOPIC_INDEX_COMPUTES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let computed = compute()?;
    let mut cache = READ_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(slot) = cache.slot_mut(&key) {
        match (preview, egress) {
            (false, _) => slot.topic_summary = Some(computed.clone()),
            (true, false) => slot.topic_preview_local = Some(computed.clone()),
            (true, true) => slot.topic_preview_egress = Some(computed.clone()),
        }
    }
    Ok(computed)
}

pub fn current_kind(db: &Connection, kind: &str, at: &str, tier: i64) -> Result<Vec<Value>> {
    ceiling(tier)?;
    let prefix = if SUMMARIES.contains(&kind) {
        projection(db)?
    } else {
        non_summary_projection(db)?
    };
    rows(
        db,
        &format!("{prefix} SELECT * FROM visible WHERE kind=?4 ORDER BY seq DESC"),
        (tier, at, None::<&str>, kind),
    )
}

pub fn history_candidates(
    db: &Connection,
    privacy: i64,
    cutoff: &str,
    at: &str,
) -> Result<Vec<Value>> {
    ceiling(privacy)?;
    let week = DateTime::parse_from_rfc3339(cutoff)
        .ok()
        .and_then(|date| date.checked_sub_signed(Duration::days(7)))
        .ok_or("invalid_timestamp")?
        .to_utc()
        .to_rfc3339_opts(SecondsFormat::Micros, false);
    rows(db,&format!("{},
        eligible AS (SELECT id,seq,decided,topic FROM visible
            WHERE kind IN ('episode','experience','insight') AND privacy=?1 AND decided<=?2),
        older AS MATERIALIZED (SELECT e.*,coalesce((
            SELECT max(run) FROM run_memories WHERE role='context' AND memory=e.id),0) AS seen
            FROM eligible e WHERE e.decided<?4),
        backlog AS (SELECT id,seq FROM older WHERE topic=(SELECT topic FROM older ORDER BY seen,seq LIMIT 1)
            ORDER BY seen,seq LIMIT 4),
        recent AS (SELECT id,seq FROM eligible WHERE decided>=?4
            ORDER BY decided DESC,seq DESC LIMIT (8-(SELECT count(*) FROM backlog))),
        chosen AS (SELECT id,0 AS priority FROM backlog UNION ALL SELECT id,1 FROM recent)
        SELECT m.*,t.topic FROM chosen c JOIN memories m ON m.id=c.id JOIN memory_topics t ON t.memory=m.id
        ORDER BY c.priority,m.decided DESC,m.seq DESC",projection(db)?),(privacy,at,None::<&str>,week))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{owner, propose, search, topics};
    use evernook_storage::{Ledger, capture_local, now};
    use serde_json::json;
    use std::sync::atomic::Ordering;

    fn add_memory(
        ledger: &Ledger,
        kind: &str,
        slot: &str,
        body: &str,
        extra: Value,
    ) -> Result<(String, String)> {
        let (ev_id, mem_id) = ledger.write(|db| {
            let (ev, _) = capture_local(
                db,
                "@notes",
                &json!({"session":"cache-test","source":evernook_storage::id(),"role":"user","text":body}),
            )?;
            let mut draft = json!({
                "kind": kind,
                "slot": slot,
                "text": body,
                "refs": [{"id": ev, "start": 0, "end": body.chars().count(), "quote": body}]
            });
            draft
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let id = propose(db, &draft)?;
            Ok((ev, id))
        })?;
        owner(
            ledger,
            "owner_decide",
            &json!({"id": mem_id, "accept": true}),
        )?;
        Ok((ev_id, mem_id))
    }

    #[test]
    fn read_cache_invalidates_on_writes_exclusions_and_time_boundaries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ledger = Ledger::create(dir.path().join("book"))?;
        let t_valid = "2099-02-01T00:00:00.000000+00:00";
        let t_before_valid = "2099-01-31T23:59:59.999999+00:00";
        let t_expires = "2099-03-01T00:00:00.000000+00:00";
        let t_before_expires = "2099-02-28T23:59:59.999999+00:00";
        let t_block = "2099-04-01T00:00:00.000000+00:00";
        let t_before_block = "2099-03-31T23:59:59.999999+00:00";

        let (user_ev, user_id) = add_memory(
            &ledger,
            "user",
            "answer_format",
            "偏好简明列表",
            json!({"valid_at": t_valid, "expires_at": t_expires}),
        )?;
        let (_fact_ev, fact_id) = add_memory(
            &ledger,
            "fact",
            "venue",
            "会场在东楼",
            json!({"topic": "工作项目"}),
        )?;
        // Also insert a future fact_block to verify block-boundary invalidation.
        ledger.write(|db| {
            let seq: i64 =
                db.query_row("SELECT seq FROM memories WHERE id=?", [&fact_id], |r| {
                    r.get(0)
                })?;
            db.execute(
                "INSERT INTO fact_blocks(slot, valid, known, cutoff) VALUES ('venue', ?1, ?2, ?3)",
                (t_block, now(), seq),
            )?;
            Ok(())
        })?;

        // 1. Before t_valid: user preference is not yet effective; repeated calls hit cache.
        ledger.read(|db| {
            let r0 = RECENT_COMPUTES.load(Ordering::Relaxed);
            let t0 = TOPIC_INDEX_COMPUTES.load(Ordering::Relaxed);
            let first_recent = search::recent(&Scope::new(db, t_before_valid, 0, None))?;
            let first_topics =
                topics::index(&Scope::new(db, t_before_valid, 0, None), false, true)?;
            assert!(first_recent.get("user").is_none_or(Vec::is_empty));
            assert_eq!(first_topics.len(), 1);
            let r1 = RECENT_COMPUTES.load(Ordering::Relaxed);
            let t1 = TOPIC_INDEX_COMPUTES.load(Ordering::Relaxed);
            assert!(r1 > r0 && t1 > t0);

            // Second read at same instant must hit cache without recomputing.
            let second_recent = search::recent(&Scope::new(db, t_before_valid, 0, None))?;
            let second_topics =
                topics::index(&Scope::new(db, t_before_valid, 0, None), false, true)?;
            assert_eq!(second_recent.len(), first_recent.len());
            assert_eq!(second_topics, first_topics);
            assert_eq!(RECENT_COMPUTES.load(Ordering::Relaxed), r1);
            assert_eq!(TOPIC_INDEX_COMPUTES.load(Ordering::Relaxed), t1);
            Ok(())
        })?;

        // 2. Cross valid boundary -> user preference becomes visible (cache invalidates!).
        ledger.read(|db| {
            let at_valid = search::recent(&Scope::new(db, t_valid, 0, None))?;
            assert_eq!(at_valid["user"].len(), 1);
            assert_eq!(at_valid["user"][0].id, user_id);
            let topics_valid = topics::index(&Scope::new(db, t_valid, 0, None), false, true)?;
            assert_eq!(topics_valid.len(), 2);

            // Exclusion bypasses cache without polluting it.
            let excluded = search::recent(&Scope::new(db, t_valid, 0, Some(&user_ev)))?;
            assert!(excluded.get("user").is_none_or(Vec::is_empty));
            let after_exclude = search::recent(&Scope::new(db, t_valid, 0, None))?;
            assert_eq!(after_exclude["user"].len(), 1);

            // 1 µs before expires -> still visible.
            let still_live = search::recent(&Scope::new(db, t_before_expires, 0, None))?;
            assert_eq!(still_live["user"].len(), 1);

            // 3. Cross expires boundary -> user preference expires (cache invalidates!).
            let expired = search::recent(&Scope::new(db, t_expires, 0, None))?;
            assert!(expired.get("user").is_none_or(Vec::is_empty));
            let topics_expired = topics::index(&Scope::new(db, t_expires, 0, None), false, true)?;
            assert_eq!(topics_expired.len(), 1);

            // 4. Cross fact_blocks future valid boundary -> blocked fact disappears!
            let before_block =
                topics::index(&Scope::new(db, t_before_block, 0, None), false, true)?;
            assert_eq!(before_block.len(), 1);
            let at_block = topics::index(&Scope::new(db, t_block, 0, None), false, true)?;
            assert!(at_block.is_empty());
            Ok(())
        })?;

        // 5. Write invalidates cache immediately at the same timestamp.
        add_memory(&ledger, "soul", "tone", "保持简洁温和", json!({}))?;
        ledger.read(|db| {
            let after_write = search::recent(&Scope::new(db, t_block, 0, None))?;
            assert_eq!(after_write["soul"].len(), 1);
            assert_eq!(after_write["soul"][0].body, "保持简洁温和");
            let topics_after = topics::index(&Scope::new(db, t_block, 0, None), false, true)?;
            assert_eq!(topics_after.len(), 1);
            assert_eq!(topics_after[0]["topic"], "助理设定");
            Ok(())
        })?;

        // 6. Pending user conflict valid/expires boundaries invalidate cache.
        let t_conf_start = "2099-05-01T00:00:00.000000+00:00";
        let t_conf_end = "2099-06-01T00:00:00.000000+00:00";
        let t_before_conf = "2099-04-30T23:59:59.999999+00:00";
        add_memory(&ledger, "user", "style", "默认输出中文", json!({}))?;
        ledger.write(|db| {
            let (ev, _) = capture_local(
                db,
                "@notes",
                &json!({"session":"conf","source":evernook_storage::id(),"role":"user","text":"五月改用英文"}),
            )?;
            propose(
                db,
                &json!({
                    "kind": "user",
                    "slot": "style",
                    "text": "五月改用英文",
                    "valid_at": t_conf_start,
                    "expires_at": t_conf_end,
                    "refs": [{"id": ev, "start": 0, "end": 6, "quote": "五月改用英文"}]
                }),
            )?;
            Ok(())
        })?;
        ledger.read(|db| {
            let pre = search::recent(&Scope::new(db, t_before_conf, 0, None))?;
            assert_eq!(pre["user"].len(), 1);
            let during = search::recent(&Scope::new(db, t_conf_start, 0, None))?;
            assert!(during.get("user").is_none_or(Vec::is_empty));
            let post = search::recent(&Scope::new(db, t_conf_end, 0, None))?;
            assert_eq!(post["user"].len(), 1);
            Ok(())
        })
    }

    #[test]
    fn read_cache_evicts_other_tiers_on_advance_and_on_explicit_invalidate() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ledger = Ledger::create(dir.path().join("book"))?;
        add_memory(&ledger, "soul", "tone", "温和简洁", json!({}))?;
        let identity: String =
            ledger.read(|db| Ok(db.query_row("SELECT identity FROM ledger", [], |r| r.get(0))?))?;
        let t = now();

        // Populate tier=1 (Private) cache slot.
        ledger.read(|db| {
            let _ = search::recent(&Scope::new(db, &t, 1, None))?;
            Ok(())
        })?;
        {
            let cache = READ_CACHE.lock().unwrap();
            assert!(
                cache
                    .entries
                    .keys()
                    .any(|k| k.identity == identity && k.tier == 1)
            );
        }

        // A Normal write advances change_seq; a subsequent Normal (tier=0) read
        // sweeps the now-stale tier=1 entry out of RAM automatically.
        add_memory(&ledger, "user", "fmt", "要点列表", json!({}))?;
        let t2 = now();
        ledger.read(|db| {
            let _ = search::recent(&Scope::new(db, &t2, 0, None))?;
            Ok(())
        })?;
        {
            let cache = READ_CACHE.lock().unwrap();
            assert!(
                !cache
                    .entries
                    .keys()
                    .any(|k| k.identity == identity && k.tier == 1)
            );
            assert!(
                cache
                    .entries
                    .keys()
                    .any(|k| k.identity == identity && k.tier == 0)
            );
        }

        // Explicit invalidate_read_cache clears all remaining entries for this ledger.
        invalidate_read_cache(&identity);
        {
            let cache = READ_CACHE.lock().unwrap();
            assert!(!cache.entries.keys().any(|k| k.identity == identity));
        }
        Ok(())
    }

    #[test]
    fn non_summary_projection_matches_full_projection_for_preface_kinds() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ledger = Ledger::create(dir.path().join("book"))?;
        add_memory(&ledger, "soul", "tone", "语气温和", json!({}))?;
        add_memory(&ledger, "user", "answer_detail", "简短回答", json!({}))?;
        add_memory(&ledger, "active", "task1", "提醒我整理笔记", json!({}))?;
        add_memory(&ledger, "care", "care1", "提醒我按时休息", json!({}))?;
        ledger.read(|db| {
            let at = now();
            let full = rows(
                db,
                &format!(
                    "{} SELECT id,kind,slot FROM visible WHERE kind IN ('soul','user','active','care') ORDER BY seq DESC",
                    projection(db)?
                ),
                (0i64, &at, None::<&str>),
            )?;
            let fast = rows(
                db,
                &format!(
                    "{} SELECT id,kind,slot FROM visible WHERE kind IN ('soul','user','active','care') ORDER BY seq DESC",
                    non_summary_projection(db)?
                ),
                (0i64, &at, None::<&str>),
            )?;
            assert_eq!(fast, full);
            assert_eq!(fast.len(), 4);
            Ok(())
        })
    }
}
