//! Publish derived rows, source receipts and run diagnostics atomically.
use super::{Attempt, after, reconcile};
use crate::{
    SOURCE_WINDOW,
    drafts::{key, revision},
    providers::Router,
    runs::{draft_error, safe_error},
};
use evernook_memory::{fact_at, propose};
use evernook_storage::{Result, now};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

fn duplicate(db: &Connection, target: &Value, draft: &Value) -> Result<bool> {
    if !matches!(draft["action"].as_str(), Some("correct" | "change"))
        || target["action"] == "dispute"
        || !draft["valid_at"].is_null()
        || !draft["expires_at"].is_null()
        || !target["expires"].is_null()
    {
        return Ok(false);
    }
    let Some(draft_text) = draft["text"].as_str() else {
        return Ok(false);
    };
    let Some(target_body) = target["body"].as_str() else {
        return Ok(false);
    };
    let exact_text = draft_text == target_body;
    let norm_same = reconcile::same_fact_text(draft_text, target_body);
    if !exact_text && !norm_same {
        return Ok(false);
    }
    let key = target["id"].as_str().ok_or("invalid_draft")?;
    if let Some(topic) = draft["topic"].as_str()
        && !db
            .prepare_cached("SELECT 1 FROM memory_topics WHERE memory=?1 AND topic=?2")?
            .exists([key, topic])?
    {
        return Ok(false);
    }
    if norm_same {
        return Ok(true);
    }
    let mut stmt = db.prepare_cached("SELECT evidence,start,end FROM refs WHERE memory=?1")?;
    let original = stmt
        .query_map([key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let mut supplied = BTreeSet::new();
    for citation in draft["refs"].as_array().ok_or("invalid_evidence")? {
        supplied.insert((
            citation["id"]
                .as_str()
                .ok_or("invalid_evidence")?
                .to_string(),
            citation["start"].as_i64().ok_or("invalid_evidence")?,
            citation["end"].as_i64().ok_or("invalid_evidence")?,
        ));
    }
    Ok(original == supplied)
}

fn publish(
    db: &Connection,
    draft: &Value,
    at: &str,
    seen_asserts: &mut HashSet<(i64, String, Vec<String>)>,
) -> Result<String> {
    if revision(draft) {
        let tier = draft["privacy"].as_i64().ok_or("invalid_privacy")?;
        let slot = draft["slot"].as_str().ok_or("invalid_draft")?;
        let target = fact_at(db, slot, at, at, tier)?
            .filter(|v| v["id"] == draft["target"] && v["privacy"] == tier)
            .ok_or("fact_revision_conflict")?;
        if duplicate(db, &target, draft)? {
            return Err("duplicate_fact_revision".into());
        }
    }
    if let Some(reason) = reconcile::publish_dedup(db, draft, at, seen_asserts)? {
        return Err(reason.into());
    }
    propose(db, draft)
}

impl Attempt {
    fn outcome(
        &self,
        db: &Connection,
        state: &'static str,
        retry: Option<&str>,
    ) -> Result<&'static str> {
        let at = now();
        let error = if state == "stale" {
            None
        } else {
            self.failure.as_ref().map(|e| safe_error(&e.0))
        };
        let accepted = self.outputs.len() as i64;
        let conversion = self.conversion.values().sum::<usize>() as i64;
        let validation = self.validation.values().sum::<usize>() as i64;
        db.execute(
            "INSERT INTO run_results VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                self.job.run,
                state,
                at,
                accepted,
                conversion,
                validation,
                error,
                retry
            ],
        )?;
        for id in &self.outputs {
            db.execute(
                "INSERT INTO run_memories VALUES(?1,'output',?2)",
                params![self.job.run, id],
            )?;
        }
        let mut reasons = self.conversion.clone();
        for (reason, count) in &self.validation {
            *reasons.entry(reason.clone()).or_default() += count;
        }
        for (reason, count) in reasons {
            db.execute(
                "INSERT INTO run_rejections VALUES(?1,?2,?3)",
                params![self.job.run, reason, count as i64],
            )?;
        }
        if state != "stale" {
            db.execute(
                "INSERT OR REPLACE INTO job_outcomes VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    self.job.id,
                    state,
                    at,
                    self.job.cutoff,
                    accepted,
                    conversion + validation,
                    error
                ],
            )?;
        }
        Ok(state)
    }

    fn retry(&self, db: &Connection, state: &'static str, at: String) -> Result<&'static str> {
        db.execute(
            "UPDATE jobs SET failures=failures+?1,lease=NULL,lease_until=NULL,retry=?2 WHERE id=?3",
            params![i64::from(self.failure.is_some()), at, self.job.id],
        )?;
        self.outcome(db, state, Some(&at))
    }

    fn publish_drafts(&mut self, db: &Connection) -> Result<()> {
        let daily = self.job.daily();
        let batch = if daily {
            self.job.cutoff.clone()
        } else {
            let windows: Vec<_> = self
                .windows
                .iter()
                .map(|w| {
                    if w.offset == 0 {
                        w.id.clone()
                    } else {
                        format!("{}@{}", w.id, w.offset)
                    }
                })
                .collect();
            key(
                "page",
                &windows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        };
        let at = now();
        let mut seen_asserts = HashSet::new();
        for (index, draft) in self.drafts.iter_mut().enumerate() {
            // A resumed dream partition may start at index zero in a later run.
            let page = if daily {
                let mut basis = vec![batch.as_str()];
                basis.extend(
                    draft["basis"]
                        .as_array()
                        .ok_or("invalid_draft")?
                        .iter()
                        .filter_map(Value::as_str),
                );
                key("dream-page", &basis)
            } else {
                batch.clone()
            };
            draft["draft_id"] = json!(key("memory", &[&self.job.id, &page, &index.to_string()]));
            match publish(db, draft, &at, &mut seen_asserts) {
                Ok(id) => self.outputs.push(id),
                Err(e)
                    if matches!(
                        e.0.as_str(),
                        "storage_unavailable" | "ledger_changed" | "local_operation_failed"
                    ) =>
                {
                    return Err(e);
                }
                Err(e) => *self.validation.entry(draft_error(&e.0).into()).or_default() += 1,
            }
        }
        Ok(())
    }

    fn progress(&self, db: &Connection, router: &Router) -> Result<bool> {
        for window in &self.windows {
            let end = (window.offset + SOURCE_WINDOW).min(window.size);
            if window.size > SOURCE_WINDOW {
                db.execute(
                    "INSERT OR REPLACE INTO micro_progress(evidence,next_offset)
                     SELECT id,?1 FROM evidence WHERE id=?2 AND hidden=0",
                    params![end as i64, window.id],
                )?;
            }
            if end == window.size {
                db.execute(
                    "INSERT INTO micro_processed SELECT id FROM evidence WHERE id=?1",
                    [&window.id],
                )?;
            }
        }
        let mut remaining = false;
        let mut ready = false;
        for tier in [0, 1] {
            if !self.job.source_ids(db, tier)?.is_empty() {
                remaining = true;
                ready |= router.selected("micro", tier, false).is_some();
            }
        }
        if remaining {
            let retry = (!ready).then(|| after(3600));
            db.execute("UPDATE jobs SET lease=NULL,lease_until=NULL,retry=?1,due=?2,failures=0 WHERE id=?3", params![retry, now(), self.job.id])?;
            self.outcome(db, "partial", retry.as_deref())?;
        }
        Ok(remaining)
    }

    fn has(&self, state: &str) -> bool {
        self.partitions.values().any(|v| v == state)
    }

    pub(super) fn commit(&mut self, db: &Connection, router: &Router) -> Result<&'static str> {
        let current = db
            .prepare_cached(
                "SELECT 1 FROM jobs WHERE id=?1 AND lease=?2 AND cutoff=?3 AND finished IS NULL",
            )?
            .exists(params![self.job.id, self.job.lease, self.job.cutoff])?;
        if !current || self.stale && self.windows.is_empty() && !self.has("completed") {
            return self.outcome(db, "stale", None);
        }
        if self.job.daily() {
            if self.partitions.is_empty() {
                return self.retry(db, "no_evidence", after(900));
            }
        } else {
            if self.failure.is_some() {
                return self.retry(db, "retry", self.job.retry_at());
            }
            if self.sources.iter().any(|ids| !ids.is_empty())
                && self.sources.iter().enumerate().all(|(tier, ids)| {
                    ids.is_empty() || router.selected("micro", tier as i64, false).is_none()
                })
            {
                return self.retry(db, "model_unconfigured", after(3600));
            }
        }
        self.publish_drafts(db)?;
        if self.job.daily() {
            for (tier, state) in &self.partitions {
                db.execute(
                    "INSERT OR REPLACE INTO dream_partitions VALUES(?1,?2,?3)",
                    params![self.job.id, tier, state],
                )?;
            }
            let retry = self.has("retry");
            if retry || self.has("waiting_model") {
                let at = if self.failure.is_some() {
                    self.job.retry_at()
                } else {
                    after(if retry { 0 } else { 3600 })
                };
                let state = if self.has("completed") {
                    "partial"
                } else if retry {
                    "retry"
                } else {
                    "model_unconfigured"
                };
                return self.retry(db, state, at);
            }
        } else if self.progress(db, router)? {
            return Ok("partial");
        }
        db.execute(
            "UPDATE jobs SET finished=?1,lease=NULL,lease_until=NULL,retry=NULL WHERE id=?2",
            params![now(), self.job.id],
        )?;
        self.outcome(db, "completed", None)
    }
}
