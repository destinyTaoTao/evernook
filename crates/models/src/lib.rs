//! Background jobs and authorized model access for one local ledger.

// Unit tests can control the selection clock and reuse the integration provider.
#[cfg(test)]
extern crate self as evernook_models;
#[cfg(test)]
#[path = "../tests/workflow/dispatch.rs"]
mod dispatch;

mod calendar;
mod clues;
mod drafts;
mod embeddings;
mod extract;
mod jobs;
mod page;
mod prompt;
mod provider;
mod providers;
mod rerank_bridge;
mod runs;
mod schedule;
mod selection;
mod transport;
mod vector;

use evernook_storage::{Ledger, Result, authorize, identifier, now, schedule_micro};
pub use extract::{ExtractedEdge, ExtractedEntity, Extraction, ModelEntityExtractor};
pub use prompt::PromptProfile;
pub use provider::{Caller, Protocol};
use providers::{Router, Settings};
pub use rerank_bridge::ModelReranker;
pub use runs::{job_status, query_runs};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

const SOURCE_WINDOW: usize = 560;

struct State {
    router: Arc<Router>,
    settings: Settings,
    manual: bool,
    running: bool,
    stopped: bool,
    error: Option<String>,
}

impl State {
    fn check_grant(&mut self) {
        if !self.stopped && self.router.revoked() {
            self.router = Arc::new(Router::default());
            self.settings = Settings::off(self.settings.at.clone());
            self.manual = false;
            self.error = Some("provider_unconfigured".into());
        }
    }
}

/// One controller per process. Each request keeps its route snapshot and
/// checks revocation at dispatch, without blocking configuration on the network.
pub struct Models {
    ledger: Ledger,
    state: Mutex<State>,
    vectors: vector::Vectors,
}

impl Models {
    /// CLI and RPC configurations are opt-in and never load desktop grants.
    pub fn new(ledger: &Ledger, config: Option<&Path>) -> Result<Self> {
        let router = config
            .map(Router::from_file)
            .transpose()?
            .unwrap_or_default();
        let at = ledger
            .read(schedule::read)?
            .0
            .unwrap_or_else(|| schedule::DEFAULT_AT.into());
        Ok(Self {
            ledger: ledger.clone(),
            vectors: vector::Vectors::new(ledger, &router)?,
            state: Mutex::new(State {
                router: Arc::new(router),
                settings: Settings::off(at),
                manual: false,
                running: false,
                stopped: false,
                error: None,
            }),
        })
    }

    /// Only the trusted desktop entry point restores its own configuration.
    pub fn desktop(ledger: &Ledger) -> Result<Self> {
        let models = Self::new(ledger, None)?;
        match Settings::load(ledger).and_then(|loaded| {
            if let Some((_, router)) = &loaded {
                models.prepare_vectors(router)?;
            }
            Ok(loaded)
        }) {
            Ok(Some((settings, router))) => {
                let mut state = models.state()?;
                state.settings = settings;
                state.router = Arc::new(router);
            }
            Err(_) => models.state()?.error = Some("invalid_provider_config".into()),
            Ok(None) => {}
        }
        Ok(models)
    }

    fn state(&self) -> Result<MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| "models_disabled".into())
    }

    /// Desktop routes arrive after construction; create the embedding cache
    /// tables the same way a configuration file would at startup.
    fn prepare_vectors(&self, router: &Router) -> Result<()> {
        vector::Vectors::new(&self.ledger, router).map(drop)
    }

    /// Stop dispatch for this service, including pages prepared by an in-flight
    /// job. The owner's saved settings remain available on the next launch.
    pub fn revoke(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.router.revoke();
        state.stopped = true;
        state.manual = false;
    }

    /// Trusted commands. An RPC host must authorize status separately, and
    /// must never route arbitrary client-provided operation names here.
    pub fn command(&self, op: &str, args: &Value) -> Result<Value> {
        let mut data = args.as_object().cloned().ok_or("invalid_request")?;
        if data.remove("op").is_some_and(|given| given != op) {
            return Err("invalid_request".into());
        }
        let args = &Value::Object(data);
        match op {
            "run-dream" | "run-jobs" => self.manual(op, args),
            "ann-rebuild" => self.rebuild(args),
            "dream-schedule" => schedule::command(&self.ledger, args),
            "status" => self.ledger.read(job_status),
            "backfill-long" => self.backfill(args["id"].as_str().ok_or("invalid_identifier")?),
            "configure" | "organize" | "model_status" => self.desktop_command(op, args),
            _ => Err("invalid_request".into()),
        }
    }

    /// Called by the service's worker, never on its request thread.
    pub fn tick(&self) -> Result<()> {
        if self.state()?.stopped {
            return Ok(());
        }
        let jobs = self.tick_jobs();
        if self.state()?.stopped {
            return Ok(());
        }
        jobs.and(self.tick_vectors())
    }

    fn desktop_command(&self, op: &str, args: &Value) -> Result<Value> {
        let mut state = self.state()?;
        if state.stopped {
            return Err("models_disabled".into());
        }
        state.check_grant();
        match op {
            "configure" => {
                let (settings, mut router) = Settings::checked(args)?;
                self.prepare_vectors(&router)?;
                settings.save(&self.ledger, &mut router)?;
                state.router.revoke();
                state.router = Arc::new(router);
                state.settings = settings;
                state.manual = false;
                state.error = None;
            }
            _ if args != &json!({}) => return Err("invalid_request".into()),
            "organize" => {
                if !["micro", "dream"]
                    .iter()
                    .any(|task| state.router.selected(task, 0, false).is_some())
                {
                    return Err("models_disabled".into());
                }
                state.manual = true;
            }
            _ => {}
        }
        self.ledger.read(|db| {
            let mut config = state.settings.public()?;
            if state.settings.dream
                && let Some(at) = schedule::read(db)?.0
            {
                config["at"] = json!(at);
            }
            let mut result = job_status(db)?;
            result["config"] = config;
            result["routes"] = state.router.describe();
            result["error"] = json!(state.error);
            result["running"] = json!(state.running || state.manual);
            Ok(result)
        })
    }

    pub fn end_session(&self, token: &str, args: &Value) -> Result<Value> {
        self.ledger.write(|db| {
            let owner = authorize(db, token, "capture")?;
            if args.as_object().is_none_or(|fields| fields.keys().any(|k| !matches!(k.as_str(), "session" | "branch"))) {
                return Err("invalid_arguments".into());
            }
            let session = args["session"].as_str().ok_or("invalid_identifier")?;
            let branch = args.get("branch").map_or(Some("main"), Value::as_str).ok_or("invalid_identifier")?;
            identifier(session)?;
            identifier(branch)?;
            let now = now();
            let key = schedule_micro(db, &owner.entry, session, branch, &now, false)?;
            // An old completion may predate per-source receipts.
            db.execute(
                "UPDATE jobs SET finished=NULL,due=?1,retry=NULL WHERE id=?2 AND finished IS NOT NULL AND EXISTS(
               SELECT 1 FROM evidence e WHERE e.entry=jobs.entry AND e.session=jobs.session AND e.branch=jobs.branch
                 AND e.hidden=0 AND e.privacy<2 AND e.recorded<=jobs.cutoff
                 AND NOT EXISTS(SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
                 AND NOT EXISTS(SELECT 1 FROM micro_processed p WHERE p.evidence=e.id))",
                params![now, key],
            )?;
            Ok(json!(key))
        })
    }

    fn backfill(&self, id: &str) -> Result<Value> {
        identifier(id)?;
        self.ledger.write(|db| {
            let (entry, session, branch) = db
                .query_row(
                    "SELECT entry,session,branch FROM evidence
               WHERE id=?1 AND hidden=0 AND privacy<2 AND length(body)>?2",
                    params![id, SOURCE_WINDOW as i64],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()?
                .ok_or("long_source_unavailable")?;
            if db.query_row("SELECT 1 FROM micro_progress WHERE evidence=?1", [id], |_| Ok(())).optional()?.is_some() {
                return Ok(json!({"status":"already_tracked"}));
            }
            if db.execute("DELETE FROM micro_processed WHERE evidence=?1", [id])? == 0 {
                return Ok(json!({"status":"not_completed_by_legacy_worker"}));
            }
            db.execute("INSERT INTO micro_progress VALUES(?1,0)", [id])?;
            let now = now();
            let key = schedule_micro(db, &entry, &session, &branch, &now, false)?;
            db.execute("UPDATE jobs SET finished=NULL,due=?1,retry=NULL,lease=NULL,lease_until=NULL WHERE id=?2", params![now, key])?;
            Ok(json!({"status":"queued"}))
        })
    }
}
