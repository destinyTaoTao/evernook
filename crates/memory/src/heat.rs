//! Kind-aware ACT-R base-level activation and bounded access-time sketches.
//! State is tracked per ledger identity via [`HeatStore`] and only influences
//! candidate ranking — it never deletes, hides, or alters fact validity.
use crate::{
    pipeline::{FilterContext, FusedCandidate, PostFilter},
    record::Record,
};
use chrono::{DateTime, Utc};
use evernook_storage::{Ledger, Result, now};
use rusqlite::Connection;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::{LazyLock, Mutex, MutexGuard},
};

const MAX_LEDGERS: usize = 32;
const MAX_ENTRIES_PER_LEDGER: usize = 4096;
const MAX_HITS: u16 = 64;
pub(crate) const MAX_SKETCH: usize = 8;
const MIN_AGE_DAYS: f64 = 1.0 / 1440.0; // 1 minute floor avoids t^-d singularity

#[derive(Clone, Debug, Default)]
struct EntryHeat {
    pending_hits: u16,
    accesses: VecDeque<DateTime<Utc>>,
}

impl EntryHeat {
    fn record(&mut self, at: DateTime<Utc>, count: u16) {
        self.pending_hits = self.pending_hits.saturating_add(count).min(MAX_HITS);
        if self.accesses.len() >= MAX_SKETCH {
            self.accesses.pop_front();
        }
        self.accesses.push_back(at);
    }
}

#[derive(Default)]
struct LedgerHeat {
    tick: u64,
    entries: HashMap<String, EntryHeat>,
}

/// Thread-safe per-ledger heat state keyed by ledger identity.
#[derive(Default)]
pub struct HeatStore {
    ledgers: Mutex<HashMap<String, LedgerHeat>>,
    tick: Mutex<u64>,
}

impl HeatStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, LedgerHeat>> {
        self.ledgers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn next_tick(&self) -> u64 {
        let mut tick = self
            .tick
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *tick = tick.wrapping_add(1);
        *tick
    }

    /// Record one access at `at` for a memory inside the ledger identified by `identity`.
    pub fn record_access(&self, identity: &str, memory_id: &str, at: DateTime<Utc>) {
        self.accumulate(identity, [(memory_id.to_owned(), 1)], Some(at));
    }

    fn accumulate(
        &self,
        identity: &str,
        hits: impl IntoIterator<Item = (String, u16)>,
        stamp: Option<DateTime<Utc>>,
    ) {
        let tick = self.next_tick();
        let mut all = self.lock();
        if !all.contains_key(identity)
            && all.len() >= MAX_LEDGERS
            && let Some(oldest) = all
                .iter()
                .min_by_key(|(_, state)| state.tick)
                .map(|(k, _)| k.clone())
        {
            all.remove(&oldest);
        }
        let bucket = all.entry(identity.to_owned()).or_default();
        bucket.tick = tick;
        if bucket.entries.len() > MAX_ENTRIES_PER_LEDGER {
            bucket.entries.clear();
        }
        for (id, n) in hits {
            let entry = bucket.entries.entry(id).or_default();
            if let Some(at) = stamp {
                entry.record(at, n);
            } else {
                entry.pending_hits = entry.pending_hits.saturating_add(n).min(MAX_HITS);
            }
        }
    }

    /// Record displayed `memories` from a recall packet (supports `full`,
    /// `summary`, and `index` formats).
    pub fn remember(&self, ledger: &Ledger, bundle: &Value) {
        if let Some(items) = bundle["memories"]
            .as_array()
            .filter(|items| !items.is_empty())
        {
            let at = Utc::now();
            self.accumulate(
                &ledger.identity,
                items
                    .iter()
                    .filter_map(|item| Some((item["id"].as_str()?.to_owned(), 1))),
                Some(at),
            );
        }
    }

    /// Persist buffered hit counts to `recall_heat` while retaining the bounded
    /// in-memory access-time sketch. Restores failed batches alongside any
    /// concurrent hits.
    pub fn flush(&self, ledger: &Ledger) -> Result<()> {
        let batch: Vec<(String, u16)> = {
            let mut all = self.lock();
            let Some(bucket) = all.get_mut(&ledger.identity) else {
                return Ok(());
            };
            let mut out = Vec::new();
            for (id, entry) in &mut bucket.entries {
                if entry.pending_hits > 0 {
                    out.push((id.clone(), entry.pending_hits));
                    entry.pending_hits = 0;
                }
            }
            out
        };
        if batch.is_empty() {
            return Ok(());
        }
        let result = ledger.write(|db| {
            let mut update = db.prepare_cached(
                "INSERT INTO recall_heat SELECT ?1,?2,?3 WHERE EXISTS
              (SELECT 1 FROM memories WHERE id=?1) ON CONFLICT(id) DO UPDATE SET
              hits=min(64,hits+excluded.hits),seen=max(seen,excluded.seen)",
            )?;
            let at = now();
            for (id, n) in &batch {
                update.execute((id, n, &at))?;
            }
            Ok(())
        });
        if result.is_err() {
            self.accumulate(&ledger.identity, batch, None);
        }
        result
    }

    fn snapshot_entries(&self, identity: &str, ids: &[&str]) -> Vec<(u16, Vec<DateTime<Utc>>)> {
        let all = self.lock();
        let bucket = all.get(identity);
        ids.iter()
            .map(|&id| {
                bucket
                    .and_then(|b| b.entries.get(id))
                    .map(|e| (e.pending_hits, e.accesses.iter().copied().collect()))
                    .unwrap_or_default()
            })
            .collect()
    }

    pub(crate) fn rank_candidates_at(
        &self,
        identity: &str,
        db: &Connection,
        candidates: Vec<FusedCandidate>,
        now: DateTime<Utc>,
    ) -> Result<Vec<FusedCandidate>> {
        if candidates.len() < 2 {
            return Ok(candidates);
        }
        let id_refs: Vec<&str> = candidates.iter().map(|c| c.record.id.as_str()).collect();
        let keys = serde_json::to_string(&id_refs)?;
        let saved = db
            .prepare_cached(
                "SELECT id,hits,seen FROM recall_heat WHERE id IN (SELECT value FROM json_each(?))",
            )?
            .query_map([keys], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (r.get::<_, i64>(1)?, r.get::<_, String>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let buffered = self.snapshot_entries(identity, &id_refs);

        let top_score = candidates.iter().map(|c| c.score).fold(0.0f64, f64::max);
        let mut scored = Vec::with_capacity(candidates.len());
        for (pos, mut cand) in candidates.into_iter().enumerate() {
            let (persisted_hits, persisted_seen) = saved
                .get(&cand.record.id)
                .map(|(n, s)| ((*n).clamp(0, i64::from(MAX_HITS)) as u16, Some(s.as_str())))
                .unwrap_or((0, None));
            let (pending_hits, ref sketch) = buffered[pos];
            let activation = base_level_activation(
                &cand.record.kind,
                &cand.record.known,
                persisted_hits,
                pending_hits,
                persisted_seen,
                sketch,
                now,
            )?;
            let sigmoid = 1.0 / (1.0 + (-activation).exp());
            let rel_ratio = if top_score > 1e-12 {
                (cand.score / top_score).clamp(0.0, 1.0)
            } else {
                1.0 / (1 + pos) as f64
            };
            let base = 0.7 * (1.0 / (1 + pos) as f64) + 0.3 * rel_ratio;
            let combined = base + 0.060 * sigmoid + salience(&cand.record);
            cand.score = combined;
            scored.push((combined, pos, cand));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(scored.into_iter().map(|(_, _, c)| c).collect())
    }
}

/// Kind-specific ACT-R decay exponent `d`.
/// Durable facts and preferences decay slowly; episodic records decay faster.
pub(crate) fn decay_rate(kind: &str) -> f64 {
    match kind {
        "fact" | "user" | "soul" => 0.15,
        "experience" | "insight" => 0.35,
        _ => 0.50,
    }
}

fn salience(row: &Record) -> f64 {
    let kind_prior = match row.kind.as_str() {
        "fact" => 0.020,
        "experience" | "insight" => 0.012,
        _ => 0.0,
    };
    let confirmed = if row.approval.is_some() { 0.015 } else { 0.0 };
    kind_prior + confirmed
}

fn age_days(now: DateTime<Utc>, instant: DateTime<Utc>) -> f64 {
    let secs = now.signed_duration_since(instant).num_seconds().max(0) as f64;
    (secs / 86_400.0).max(MIN_AGE_DAYS)
}

/// Petrov (2006) hybrid ACT-R base-level activation combining an exact
/// bounded recent access-time sketch with a closed-form power-law tail for
/// older persisted hits.
pub(crate) fn base_level_activation(
    kind: &str,
    known_stamp: &str,
    persisted_hits: u16,
    pending_hits: u16,
    persisted_seen: Option<&str>,
    sketch: &[DateTime<Utc>],
    now: DateTime<Utc>,
) -> Result<f64> {
    let d = decay_rate(kind);
    let known = DateTime::parse_from_rfc3339(known_stamp)
        .map_err(|_| "invalid_timestamp")?
        .to_utc();
    let t_known = age_days(now, known);
    let mut sum = t_known.powf(-d);

    let mut oldest_sketch = MIN_AGE_DAYS;
    for &ts in sketch {
        let age = age_days(now, ts);
        oldest_sketch = oldest_sketch.max(age);
        sum += age.powf(-d);
    }

    let total_hits = persisted_hits
        .saturating_add(pending_hits)
        .min(MAX_HITS)
        .max(sketch.len() as u16);
    let extra = total_hits.saturating_sub(sketch.len() as u16);
    if extra > 0 {
        let t_seen = match persisted_seen {
            Some(stamp) => {
                let ts = DateTime::parse_from_rfc3339(stamp)
                    .map_err(|_| "invalid_timestamp")?
                    .to_utc();
                age_days(now, ts)
            }
            None => t_known,
        };
        let t_lo = t_seen.max(oldest_sketch);
        let t_hi = t_known.max(t_lo);
        let hist = if t_hi - t_lo > 1e-3 {
            let one_minus_d = 1.0 - d;
            f64::from(extra) * (t_hi.powf(one_minus_d) - t_lo.powf(one_minus_d))
                / (one_minus_d * (t_hi - t_lo))
        } else {
            f64::from(extra) * t_lo.powf(-d)
        };
        sum += hist;
    }

    Ok(sum.max(1e-9).ln())
}

pub(crate) struct HeatRanker;

impl PostFilter for HeatRanker {
    fn filter(
        &self,
        ctx: &FilterContext<'_>,
        candidates: Vec<FusedCandidate>,
    ) -> Result<Vec<FusedCandidate>> {
        ctx.heat
            .rank_candidates_at(&ctx.ledger.identity, ctx.scope.db, candidates, Utc::now())
    }
}

pub(crate) fn default_store() -> &'static HeatStore {
    static DEFAULT: LazyLock<HeatStore> = LazyLock::new(HeatStore::new);
    &DEFAULT
}

pub(crate) fn remember(ledger: &Ledger, bundle: &Value) {
    default_store().remember(ledger, bundle);
}

pub fn flush_heat(ledger: &Ledger) -> Result<()> {
    default_store().flush(ledger)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use evernook_storage::capture_local;
    use serde_json::json;

    #[test]
    fn actr_kind_aware_decay_retains_facts_above_stale_episodes() -> Result<()> {
        let now = DateTime::parse_from_rfc3339("2026-06-01T00:00:00+00:00")
            .unwrap()
            .to_utc();
        let old = "2026-03-01T00:00:00+00:00"; // ~92 days old
        let fact_b = base_level_activation("fact", old, 0, 0, None, &[], now)?;
        let exp_b = base_level_activation("experience", old, 0, 0, None, &[], now)?;
        let ep_b = base_level_activation("episode", old, 0, 0, None, &[], now)?;
        assert!(fact_b > exp_b && exp_b > ep_b);

        // Reinforced recent accesses increase activation monotonically.
        let recent_1 = vec![now - Duration::hours(1)];
        let recent_3 = vec![
            now - Duration::days(2),
            now - Duration::hours(6),
            now - Duration::hours(1),
        ];
        let b1 = base_level_activation("episode", old, 0, 1, None, &recent_1, now)?;
        let b3 = base_level_activation("episode", old, 0, 3, None, &recent_3, now)?;
        assert!(b3 > b1 && b1 > ep_b);
        Ok(())
    }

    #[test]
    fn heat_store_is_isolated_per_ledger_identity_and_bounds_sketch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let book_a = Ledger::create(dir.path().join("book-a"))?;
        let book_b = Ledger::create(dir.path().join("book-b"))?;
        let store = HeatStore::new();

        let id_a = book_a.write(|db| {
            let (ev, _) = capture_local(
                db,
                "@notes",
                &json!({"session":"h","source":"s1","role":"user","text":"事实甲"}),
            )?;
            crate::propose(
                db,
                &json!({"kind":"episode","slot":"a","text":"事实甲","materialize":true,
                    "refs":[{"id":ev,"start":0,"end":3,"quote":"事实甲"}]}),
            )
        })?;
        let base = Utc::now();
        for i in 0..12 {
            store.record_access(&book_a.identity, &id_a, base + Duration::seconds(i));
        }
        // Sketch stays strictly bounded to MAX_SKETCH while pending_hits tracks 12.
        let snap_a = store.snapshot_entries(&book_a.identity, &[&id_a]);
        assert_eq!(snap_a[0].0, 12);
        assert_eq!(snap_a[0].1.len(), MAX_SKETCH);
        // Unrelated ledger sees zero hits for the same ID.
        let snap_b = store.snapshot_entries(&book_b.identity, &[&id_a]);
        assert_eq!(snap_b[0].0, 0);
        assert!(snap_b[0].1.is_empty());

        // Flush writes pending hits to book_a and keeps sketch intact for ranking.
        store.flush(&book_a)?;
        let persisted: i64 = book_a.read(|db| {
            Ok(
                db.query_row("SELECT hits FROM recall_heat WHERE id=?", [&id_a], |r| {
                    r.get(0)
                })?,
            )
        })?;
        assert_eq!(persisted, 12);
        let after_flush = store.snapshot_entries(&book_a.identity, &[&id_a]);
        assert_eq!(after_flush[0].0, 0);
        assert_eq!(after_flush[0].1.len(), MAX_SKETCH);
        Ok(())
    }
}
