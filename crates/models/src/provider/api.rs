//! Public model entry points beyond background consolidation: query-time
//! reranking and endpoint discovery. Both reuse the router's privacy routing
//! and the shared transport guards.
use super::Protocol;
use crate::{
    Models,
    providers::{Provider, Router},
    transport::{Call, PROBE_OUTPUT, RERANK_INPUT},
};
use evernook_memory::redact_for_egress;
use evernook_storage::{Result, authorize, bounded_text, credential_signal};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

/// Who asks for a query-time model call.
///
/// Remote rerank is off unless `egress` is `true`, `privacy == 0`, and the
/// server explicitly granted `"rerank"` in `remote_tasks`.
pub enum Caller<'a> {
    /// A paired client token; needs `recall`, plus `private` for Private.
    Token { token: &'a str, egress: bool },
    /// An in-process caller that has already checked scopes.
    Trusted { egress: bool },
}

impl<'a> Caller<'a> {
    /// Paired token, local-only rerank (safe default).
    pub fn token(token: &'a str) -> Self {
        Self::Token {
            token,
            egress: false,
        }
    }
    /// Paired token with explicit Normal-tier remote egress opt-in.
    pub fn token_with_egress(token: &'a str, egress: bool) -> Self {
        Self::Token { token, egress }
    }
    /// In-process caller that has already verified authorization.
    pub fn trusted(egress: bool) -> Self {
        Self::Trusted { egress }
    }
    fn egress(&self) -> bool {
        match *self {
            Self::Token { egress, .. } | Self::Trusted { egress } => egress,
        }
    }
}

const RERANK_DOCS: usize = 64;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Keep `probe_all` strictly below desktop `Core::call`'s 25 s pipe timeout.
const PROBE_ALL_BUDGET: Duration = Duration::from_secs(20);

impl Models {
    /// Relevance scores for `docs` in input order, or `None` when no rerank
    /// route serves this tier. Secret is never sent. A remote route is used
    /// only for Normal, when `"rerank"` has a remote grant and the caller
    /// opts into `egress`; the query and documents are then redacted.
    pub fn rerank(
        &self,
        caller: Caller<'_>,
        query: &str,
        docs: &[String],
        privacy: i64,
    ) -> Result<Option<Vec<f32>>> {
        let router = self.state()?.router.clone();
        self.rerank_with_router(&router, caller, query, docs, privacy)
    }

    pub(crate) fn rerank_with_router(
        &self,
        router: &Router,
        caller: Caller<'_>,
        query: &str,
        docs: &[String],
        privacy: i64,
    ) -> Result<Option<Vec<f32>>> {
        if !matches!(privacy, 0 | 1) {
            return Ok(None);
        }
        if docs.len() > RERANK_DOCS
            || bounded_text(query, 4096, false).is_err()
            || docs.iter().any(|d| bounded_text(d, 8192, true).is_err())
        {
            return Err("invalid_arguments".into());
        }
        if let Caller::Token { token, .. } = caller {
            self.ledger.read(|db| {
                let owner = authorize(db, token, "recall").map_err(|e| {
                    if e.0 == "invalid_text" {
                        "permission_denied".into()
                    } else {
                        e
                    }
                })?;
                if privacy > 0 && !owner.scopes.contains("private") {
                    return Err("permission_denied".into());
                }
                Ok(())
            })?;
        }
        let local_only = privacy > 0 || !caller.egress();
        let Some(provider) = router.selected("rerank", privacy, local_only) else {
            return Ok(None);
        };
        let Some(wire) = provider.protocol().rerank() else {
            return Ok(None);
        };
        if docs.is_empty() {
            return Ok(Some(Vec::new()));
        }
        if credential_signal(query) {
            return Ok(None);
        }
        let (query, docs) = if provider.remote {
            (
                redact_for_egress(query)?,
                docs.iter()
                    .map(|d| redact_for_egress(d))
                    .collect::<Result<Vec<_>>>()?,
            )
        } else {
            (query.to_owned(), docs.to_vec())
        };
        let body = wire.rerank_body(provider, &query, &docs);
        let call = Call {
            path: wire.rerank_path(provider),
            body: Some(&body),
            input_limit: RERANK_INPUT,
            output_limit: PROBE_OUTPUT,
            timeout: provider.query_timeout(),
            retries: 0,
            deadline: None,
            verify: None,
        };
        let response = router.call(provider, &call)?;
        wire.rerank_reply(&response, docs.len()).map(Some)
    }

    /// Probe an ad-hoc route (same JSON as one `providers.<task>.<route>`
    /// entry; `model` may be omitted for discovery) for `evernook models test`
    /// and `doctor`. Validates the route with the same security checks as a
    /// config file, then lists models; no user data is sent.
    pub fn probe(route: &Value) -> Result<Value> {
        let provider: Provider =
            serde_json::from_value(route.clone()).map_err(|_| "invalid_provider_config")?;
        provider.validate_probe()?;
        Ok(probe_with(&Router::default(), &provider))
    }

    /// Probe the route this service would use for `task` and `privacy`.
    pub fn probe_route(&self, task: &str, privacy: i64) -> Result<Value> {
        let router = self.state()?.router.clone();
        let provider = router
            .selected(task, privacy, false)
            .ok_or("provider_unconfigured")?;
        Ok(probe_with(&router, provider))
    }

    /// Probe every configured route across tasks and local/remote slots,
    /// bounded to a total 20 s budget so callers (e.g. desktop pipe) never hang.
    pub fn probe_all(&self) -> Result<Value> {
        let router = self.state()?.router.clone();
        let started = Instant::now();
        let mut by_task = Map::new();
        for (task, slot, provider) in router.configured() {
            let entry = by_task
                .entry(task)
                .or_insert_with(|| Value::Object(Map::new()));
            let left = PROBE_ALL_BUDGET.saturating_sub(started.elapsed());
            entry[slot] = if left < Duration::from_millis(250) {
                json!({
                    "protocol": provider.protocol().name(),
                    "route": if provider.remote { "remote" } else { "local" },
                    "model": (!provider.model.is_empty()).then_some(provider.model.as_str()),
                    "latency_ms": 0,
                    "ok": false,
                    "reachable": false,
                    "status": Value::Null,
                    "error": "provider_timeout",
                })
            } else {
                probe_with_cap(&router, &provider, left)
            };
        }
        Ok(Value::Object(by_task))
    }

    /// Configured routes per task and tier, without key names or URLs.
    pub fn routes(&self) -> Result<Value> {
        Ok(self.state()?.router.describe())
    }
}

fn available(protocol: Protocol, model: &str, models: &[String]) -> bool {
    models.iter().any(|name| {
        name == model || (protocol == Protocol::Ollama && *name == format!("{model}:latest"))
    })
}

fn probe_with(router: &Router, provider: &Provider) -> Value {
    probe_with_cap(router, provider, PROBE_TIMEOUT)
}

fn probe_with_cap(router: &Router, provider: &Provider, cap: Duration) -> Value {
    let protocol = provider.protocol();
    let wire = protocol.chat();
    let call = Call {
        path: wire.models_path(provider),
        body: None,
        input_limit: 0,
        output_limit: PROBE_OUTPUT,
        timeout: provider.timeout().min(PROBE_TIMEOUT).min(cap),
        retries: 0,
        deadline: None,
        verify: None,
    };
    let started = Instant::now();
    let result = router.call(provider, &call);
    let latency = started.elapsed().as_millis() as u64;
    let model = (!provider.model.is_empty()).then_some(provider.model.as_str());
    let mut report = json!({
        "protocol": protocol.name(),
        "route": if provider.remote { "remote" } else { "local" },
        "model": model,
        "latency_ms": latency
    });
    match result {
        Ok(response) => {
            let models = wire.models(&response);
            report["ok"] = json!(models.is_some());
            report["reachable"] = json!(true);
            report["model_available"] = json!(
                model.and_then(|m| models.as_deref().map(|names| available(protocol, m, names)))
            );
            report["models"] = json!(models.unwrap_or_default());
            if report["ok"] == false {
                report["error"] = json!("invalid_model_response");
            }
        }
        Err(failure) => {
            report["ok"] = json!(false);
            report["reachable"] = json!(failure.status.is_some());
            report["status"] = json!(failure.status);
            report["error"] = json!(failure.code);
        }
    }
    report
}
