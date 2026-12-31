//! Durable worker. Claims and outcomes are short write transactions. There is
//! no database transaction or controller mutex held across an HTTP call.
mod publish;
pub(crate) mod reconcile;
mod reflect;

use crate::{
    Models,
    drafts::{self, Counts},
    providers::Router,
    runs::{self, partition_status, partitions},
    schedule::{self, local_time, queue_daily},
    selection::Prepared,
};
use chrono::{Duration, SecondsFormat, Utc};
use evernook_storage::{Error, Ledger, Result, id, now};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

pub struct Job {
    pub id: String,
    pub kind: String,
    pub lease: String,
    pub cutoff: String,
    pub run: i64,
    failures: i64,
}
impl Job {
    pub fn daily(&self) -> bool {
        self.kind == "dream"
    }
    fn retry_at(&self) -> String {
        after(
            30i64
                .saturating_mul(1i64 << self.failures.clamp(0, 7))
                .min(3600),
        )
    }
}

fn after(seconds: i64) -> String {
    (Utc::now() + Duration::seconds(seconds)).to_rfc3339_opts(SecondsFormat::Micros, false)
}

struct Window {
    id: String,
    offset: usize,
    size: usize,
}

struct Attempt {
    job: Job,
    sources: [HashSet<String>; 2],
    partitions: BTreeMap<i64, String>,
    drafts: Vec<Value>,
    windows: Vec<Window>,
    conversion: Counts,
    validation: Counts,
    outputs: Vec<String>,
    failure: Option<Error>,
    stale: bool,
}

impl Attempt {
    fn claim(
        db: &Connection,
        router: &Router,
        automatic: bool,
        requested: Option<&str>,
    ) -> Result<Option<Self>> {
        let micro = !automatic || router.selected("micro", 0, false).is_some();
        let dream = !automatic
            || (router.selected("dream", 0, false).is_some() && schedule::read(db)?.0.is_some());
        let current = now();
        let row = db
            .query_row(
                "SELECT id,kind,cutoff,failures FROM jobs
          WHERE finished IS NULL AND due<=?1 AND (retry IS NULL OR retry<=?1)
          AND (lease_until IS NULL OR lease_until<=?1) AND (?2 IS NULL OR id=?2)
          AND ((?3 AND kind='micro') OR (?4 AND kind='dream')) ORDER BY due,id LIMIT 1",
                params![current, requested, micro, dream],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((key, kind, cutoff, failures)) = row else {
            return Ok(None);
        };
        let lease = id();
        db.execute(
            "UPDATE jobs SET lease=?1,lease_until=?2 WHERE id=?3",
            params![lease, after(600), key],
        )?;
        let run = db.query_row(
            "INSERT INTO run_attempts(job,lease,started) VALUES(?1,?2,?3) RETURNING seq",
            params![key, lease, current],
            |r| r.get(0),
        )?;
        let job = Job {
            id: key,
            kind,
            lease,
            cutoff,
            run,
            failures,
        };
        let sources = [job.source_ids(db, 0)?, job.source_ids(db, 1)?];
        let partitions = if job.daily() {
            partitions(db, &job.id)?
        } else {
            BTreeMap::new()
        };
        Ok(Some(Self {
            job,
            sources,
            partitions,
            drafts: vec![],
            windows: vec![],
            conversion: Counts::new(),
            validation: Counts::new(),
            outputs: vec![],
            failure: None,
            stale: false,
        }))
    }

    fn mark(&mut self, privacy: i64, state: &str) {
        if self.job.daily() {
            self.partitions.insert(privacy, state.into());
        }
    }

    fn process(&mut self, ledger: &Ledger, router: &Router) -> Result<()> {
        for privacy in [0, 1] {
            if matches!(
                self.partitions.get(&privacy).map(String::as_str),
                Some("completed" | "no_visible_sources")
            ) {
                continue;
            }
            let ids = &self.sources[privacy as usize];
            if ids.is_empty() {
                if self.partitions.contains_key(&privacy) {
                    self.mark(privacy, "no_visible_sources");
                }
                continue;
            }
            let Some(provider) = router.selected(&self.job.kind, privacy, false) else {
                self.mark(privacy, "waiting_model");
                continue;
            };
            let (semantic, audited) =
                reconcile::prefetch_semantic(ledger, router, &self.job, privacy, ids);
            let page = match self
                .job
                .prepare(ledger, privacy, provider, ids, &semantic, &audited)?
            {
                Prepared::Ready(page) => page,
                Prepared::Empty => {
                    self.mark(privacy, "no_visible_sources");
                    continue;
                }
                Prepared::Stale => {
                    self.mark(privacy, "retry");
                    self.stale = true;
                    break;
                }
                Prepared::Refresh => {
                    self.mark(privacy, "retry");
                    continue;
                }
            };
            let verify = || self.job.still_valid(ledger, &page);
            let output = match page.summarize(router, &self.job.kind, privacy, Some(&verify)) {
                Ok(output) => output,
                Err(error) => {
                    self.failure = Some(error);
                    if !self.job.daily() {
                        break;
                    }
                    self.mark(privacy, "retry");
                    continue;
                }
            };
            self.mark(privacy, "completed");
            if !self.job.daily() {
                self.windows.extend(page.sources.iter().map(|s| Window {
                    id: s.id.clone(),
                    offset: s.offset,
                    size: s.text.chars().count(),
                }));
            }
            let mut converted = drafts::convert(
                &page,
                &self.job.id,
                privacy,
                provider.remote,
                output,
                &mut self.conversion,
            );
            reconcile::dedup_semantic(
                ledger,
                router,
                &self.job,
                privacy,
                &mut converted,
                &page,
                &mut self.validation,
            );
            let existing_slots: HashSet<(String, String)> = converted
                .iter()
                .filter_map(|d| {
                    Some((
                        d["kind"].as_str()?.to_owned(),
                        d["slot"].as_str()?.to_owned(),
                    ))
                })
                .collect();
            self.drafts.extend(converted);
            if self.job.daily() && provider.reflect {
                match reflect::run(
                    ledger,
                    router,
                    &self.job,
                    privacy,
                    provider,
                    &existing_slots,
                    &mut self.conversion,
                ) {
                    Ok(disputes) => self.drafts.extend(disputes),
                    Err(error) => {
                        if self.failure.is_none() {
                            self.failure = Some(error);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn run_due(
    ledger: &Ledger,
    router: &Router,
    automatic: bool,
    key: Option<&str>,
) -> Result<&'static str> {
    if router.revoked() {
        return Err("provider_unconfigured".into());
    }
    let Some(mut attempt) = ledger.write(|db| Attempt::claim(db, router, automatic, key))? else {
        return Ok("idle");
    };
    attempt.process(ledger, router)?;
    let state = ledger.write(|db| attempt.commit(db, router))?;
    // Report a transport failure only after its durable retry receipt commits.
    if state == "retry"
        && let Some(error) = attempt.failure
    {
        return Err(error);
    }
    Ok(state)
}

fn manual_day(db: &Connection, router: &Router, today: &str) -> Result<String> {
    let at = now();
    let mut stmt = db.prepare(
        "SELECT DISTINCT p.job FROM dream_partitions p JOIN jobs j ON j.id=p.job
        WHERE j.finished IS NULL AND j.lease IS NULL AND j.retry>?1 AND p.state='waiting_model'",
    )?;
    let waiting = stmt
        .query_map([&at], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for key in waiting {
        let parts = partitions(db, &key)?;
        if !parts.values().any(|s| s == "retry")
            && parts.iter().any(|(&privacy, state)| {
                state == "waiting_model" && router.selected("dream", privacy, false).is_some()
            })
        {
            db.execute(
                "UPDATE jobs SET retry=NULL WHERE id=?1 AND lease IS NULL AND finished IS NULL",
                [&key],
            )?;
        }
    }
    Ok(db
        .query_row(
            "SELECT id FROM jobs WHERE kind='dream' AND finished IS NULL ORDER BY
        (due<=?1 AND (retry IS NULL OR retry<=?1) AND (lease_until IS NULL OR lease_until<=?1)) DESC,
        due,id LIMIT 1",
            [at],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| format!("dream:{today}")))
}

fn run_dream(ledger: &Ledger, router: &Router) -> Result<Value> {
    let local = local_time();
    queue_daily(ledger, false, local)?;
    let key = ledger.write(|db| manual_day(db, router, &local.date_naive().to_string()))?;
    let state = run_due(ledger, router, false, Some(&key))?;
    ledger.read(|db| {
        let row = db
            .query_row("SELECT finished IS NOT NULL,lease_until>?1,retry FROM jobs WHERE id=?2", params![now(), key], |r| {
                Ok((r.get::<_, bool>(0)?, r.get::<_, Option<bool>>(1)?.unwrap_or(false), r.get::<_, Option<String>>(2)?))
            })
            .optional()?;
        let parts = partition_status(db, &key)?;
        let has = |state: &str| parts.as_object().is_some_and(|entries| entries.values().any(|s| s == state));
        let status = match (state, &row) {
            ("model_unconfigured", _) => "waiting_model",
            ("idle", None) => "no_new_evidence",
            ("idle", Some((true, _, _))) => "already_completed",
            ("idle", Some((_, true, _))) => "running",
            ("idle", _) if has("waiting_model") && !has("retry") => "waiting_model",
            ("idle", _) => "deferred",
            _ => state,
        };
        let retry = row.and_then(|(finished, _, retry)| if finished { None } else { retry });
        Ok(json!({"status":status,"day":key.trim_start_matches("dream:"),"partitions":parts,"retry_at":retry}))
    })
}

impl Models {
    pub(crate) fn manual(&self, op: &str, args: &Value) -> Result<Value> {
        let router = self.state()?.router.clone();
        if op == "run-dream" {
            return run_dream(&self.ledger, &router);
        }
        if let Some(daily) = args.get("daily")
            && daily.as_bool().ok_or("invalid_request")?
        {
            queue_daily(&self.ledger, false, local_time())?;
        }
        Ok(json!({"status":run_due(&self.ledger,&router,false,None)?}))
    }

    pub(crate) fn tick_jobs(&self) -> Result<()> {
        let (router, manual) = {
            let mut state = self.state()?;
            state.check_grant();
            if state.stopped
                || state.running
                || !["micro", "dream"]
                    .iter()
                    .any(|task| state.router.selected(task, 0, false).is_some())
            {
                return Ok(());
            }
            state.running = true;
            (state.router.clone(), std::mem::take(&mut state.manual))
        };
        let result = (|| -> Result<bool> {
            if router.selected("dream", 0, false).is_some() {
                if manual {
                    run_dream(&self.ledger, &router)?;
                } else {
                    queue_daily(&self.ledger, true, local_time())?;
                }
            }
            let outcome = run_due(&self.ledger, &router, true, None)?;
            Ok(outcome != "idle" || manual)
        })();
        let mut state = self.state()?;
        state.running = false;
        if !Arc::ptr_eq(&state.router, &router) {
            return Ok(());
        }
        match result {
            Ok(worked) => {
                if worked {
                    state.error = None;
                }
                Ok(())
            }
            Err(e) => {
                state.error = Some(runs::safe_error(&e.0).to_owned());
                Err(e)
            }
        }
    }
}
