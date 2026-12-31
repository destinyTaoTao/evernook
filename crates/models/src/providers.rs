//! A file can describe several routes. Selecting a remote route also requires
//! an independent grant for that specific task.
use crate::{prompt::PromptProfile, provider::Protocol, schedule};
use evernook_storage::{
    Ledger, Result, bounded_text, credential_signal, id, verify_private_file, write_private,
};
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Read,
    net::IpAddr,
    path::Path,
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const TASKS: [&str; 4] = ["micro", "dream", "embedding", "rerank"];
const INVALID: &str = "invalid_provider_config";
const FILE: &str = "desktop-models.json";
const DESKTOP_LIMIT: usize = 8192;

// Only this commit marker goes into the ledger. A restored snapshot has
// neither the private file nor authority to turn a model on.
struct DesktopGrant {
    ledger: Ledger,
    revision: String,
    digest: [u8; 32],
}

fn desktop_file(ledger: &Ledger) -> Result<Option<Vec<u8>>> {
    let path = ledger.root.join(FILE);
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(_) => verify_private_file(&path)?,
    }
    Ok(Some(read_limited(&path, DESKTOP_LIMIT)?))
}

impl DesktopGrant {
    // Commit the legacy baseline before the first replacement, including when
    // no file exists. Otherwise a failed first save would look like a 0.5 grant.
    fn initialize(ledger: &Ledger, legacy: Option<[u8; 32]>) -> Result<()> {
        ledger.write(|db| {
            if !db.table_exists(None, "desktop_grant")? {
                db.execute_batch(
                    "CREATE TABLE desktop_grant(
                        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                        revision TEXT NOT NULL, digest BLOB NOT NULL)",
                )?;
                if let Some(digest) = legacy {
                    db.execute(
                        "INSERT INTO desktop_grant VALUES(1,?,?)",
                        params![id(), digest],
                    )?;
                }
            }
            Ok(())
        })
    }

    fn current(&self) -> Result<bool> {
        let Some(raw) = desktop_file(&self.ledger)? else {
            return Ok(false);
        };
        if Sha256::digest(raw).as_slice() != self.digest {
            return Ok(false);
        }
        self.ledger.read(|db| {
            Ok(db
                .prepare(
                    "SELECT 1 FROM desktop_grant WHERE singleton=1 AND revision=? AND digest=?",
                )?
                .exists(params![self.revision, self.digest])?)
        })
    }
}

/// Ollama `keep_alive` value: duration string ("10m", "0", "-1") or integer
/// seconds (0 to unload immediately, -1 to keep loaded).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum KeepAlive {
    Duration(String),
    Seconds(i64),
}

impl KeepAlive {
    fn valid(&self) -> bool {
        static KEEP: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^-?[0-9]{1,6}(?:\.[0-9]{1,3})?(?:ms|s|m|h)?$").unwrap());
        match self {
            Self::Duration(s) => KEEP.is_match(s),
            Self::Seconds(n) => (-1..=86_400).contains(n),
        }
    }
}

/// One route. Fields added after 0.6 are optional; a route without
/// `protocol` keeps the 0.6 OpenAI-compatible request exactly, except that a
/// local route without `timeout` now waits up to 120 s instead of 12 s.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Provider {
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub remote: bool,
    pub key_env: Option<String>,
    /// Seconds per attempt. Default 12 for remote, 120 for local routes.
    #[serde(default, alias = "timeout_secs")]
    pub timeout: Option<f64>,
    #[serde(default)]
    pub json_mode: bool,
    pub thinking: Option<bool>,
    #[serde(default = "default_query_timeout")]
    pub query_timeout: f64,
    #[serde(default)]
    pub protocol: Option<Protocol>,
    /// Send the drafts JSON Schema. Defaults to on when `protocol` is set;
    /// a 400/404/422 reply falls back once to JSON mode or plain text.
    #[serde(default)]
    pub json_schema: Option<bool>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub temperature: Option<f64>,
    /// Extra attempts after 408/429/5xx or a refused connection (0..=4).
    /// Defaults to 2 when `protocol` is set, 0 on legacy 0.6 configs.
    #[serde(default)]
    pub retries: Option<u8>,
    /// Ollama only, e.g. "10m", "0", -1 or 0.
    #[serde(default)]
    pub keep_alive: Option<KeepAlive>,
    /// Ollama only: context window passed as `options.num_ctx`.
    #[serde(default)]
    pub num_ctx: Option<u32>,
    /// Chat prompt profile: `"standard"` (default) or `"compact"` (3B-8B local).
    #[serde(default)]
    pub prompt_profile: Option<PromptProfile>,
    /// Dream only: opt-in reflection pass surfacing fact contradictions as
    /// pending `dispute` proposals citing both sides' evidence.
    #[serde(default)]
    pub reflect: bool,
}

const REMOTE_TIMEOUT: f64 = 12.;
const LOCAL_TIMEOUT: f64 = 120.;

fn default_query_timeout() -> f64 {
    1.
}

impl Provider {
    pub fn protocol(&self) -> Protocol {
        self.protocol.unwrap_or_default()
    }
    fn timeout_secs(&self) -> f64 {
        self.timeout.unwrap_or(if self.remote {
            REMOTE_TIMEOUT
        } else {
            LOCAL_TIMEOUT
        })
    }
    pub fn timeout(&self) -> Duration {
        Duration::from_secs_f64(self.timeout_secs())
    }
    pub fn query_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.timeout_secs().min(self.query_timeout))
    }
    pub fn structured(&self) -> bool {
        self.json_schema.unwrap_or(self.protocol.is_some())
    }
    pub fn max_tokens(&self) -> u32 {
        self.max_tokens.unwrap_or(2400)
    }
    pub fn retries(&self) -> u8 {
        self.retries
            .unwrap_or(if self.protocol.is_some() { 2 } else { 0 })
    }
    /// Integer 0 by default, exactly as 0.6 sent it.
    pub fn temperature(&self) -> Value {
        self.temperature.map_or(Value::from(0), Value::from)
    }
    pub fn prompt_profile(&self) -> PromptProfile {
        self.prompt_profile.unwrap_or_default()
    }

    fn validate_for(&self, task: &str) -> Result<()> {
        if !self.protocol().supports(task) {
            return Err("provider_protocol_unsupported".into());
        }
        if !matches!(task, "micro" | "dream") && self.prompt_profile.is_some() {
            return Err(INVALID.into());
        }
        if task != "dream" && self.reflect {
            return Err(INVALID.into());
        }
        self.validate()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        self.validate_inner(true)
    }

    /// Discovery probes may omit `model` to list available models on a server.
    pub(crate) fn validate_probe(&self) -> Result<()> {
        self.validate_inner(false)
    }

    fn validate_inner(&self, require_model: bool) -> Result<()> {
        static NAME: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Z_][A-Z_0-9]{0,63}$").unwrap());
        static SEGMENT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._-]{1,128}$").unwrap());
        bounded_text(&self.base_url, 2048, false).map_err(|_| INVALID)?;
        bounded_text(&self.model, 256, !require_model).map_err(|_| INVALID)?;
        let protocol = self.protocol();
        if !(0.25..=300.).contains(&self.timeout_secs())
            || !(0.25..=3.).contains(&self.query_timeout)
            || !(16..=32768).contains(&self.max_tokens())
            || self.temperature.is_some_and(|t| !(0.0..=2.0).contains(&t))
            || self.retries() > 4
            || (protocol != Protocol::Ollama
                && (self.keep_alive.is_some() || self.num_ctx.is_some()))
            || self.keep_alive.as_ref().is_some_and(|k| !k.valid())
            || self
                .num_ctx
                .is_some_and(|n| !(256..=1_048_576).contains(&n))
            || (protocol == Protocol::Gemini
                && !self.model.is_empty()
                && !SEGMENT.is_match(&self.model))
            || (protocol == Protocol::Anthropic && self.thinking == Some(true))
            || self
                .key_env
                .as_ref()
                .is_some_and(|name| !NAME.is_match(name) || credential_signal(name))
            || self.base_url.contains(['\\', '#', '?'])
            || self.model.chars().any(char::is_control)
            || [&self.base_url, &self.model]
                .into_iter()
                .any(|s| credential_signal(s))
        {
            return Err(INVALID.into());
        }
        // Use the transport's own URI parser. Never treat a hostname that
        // happens to resolve to a local address as an attested local model.
        let uri = self
            .base_url
            .parse::<ureq::http::Uri>()
            .map_err(|_| INVALID)?;
        let authority = uri.authority().ok_or(INVALID)?.as_str();
        let host = uri.host().filter(|name| !name.is_empty()).ok_or(INVALID)?;
        if !authority.is_ascii()
            || authority.contains(['@', '%'])
            || (authority.len() != host.len() && uri.port_u16().unwrap_or(0) == 0)
        {
            return Err(INVALID.into());
        }
        if self.remote {
            if uri.scheme_str() != Some("https") {
                return Err("remote_https_required".into());
            }
        } else {
            let address = host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(host);
            if !matches!(uri.scheme_str(), Some("http" | "https"))
                || !address.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
            {
                return Err("local_loopback_required".into());
            }
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Router {
    #[serde(default)]
    providers: HashMap<String, HashMap<String, Provider>>,
    #[serde(default)]
    remote_tasks: HashSet<String>,
    #[serde(skip)]
    revoked: AtomicBool,
    #[serde(skip)]
    grant: Option<DesktopGrant>,
}

impl Router {
    pub fn from_file(path: &Path) -> Result<Self> {
        let data = read_limited(path, 32768).map_err(|_| INVALID)?;
        let router: Router =
            serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data))
                .map_err(|_| INVALID)?;
        if !router
            .providers
            .keys()
            .chain(&router.remote_tasks)
            .all(|name| TASKS.contains(&name.as_str()))
        {
            return Err(INVALID.into());
        }
        for (task, routes) in &router.providers {
            for (route, provider) in routes {
                if route != if provider.remote { "remote" } else { "local" } {
                    return Err(INVALID.into());
                }
                provider.validate_for(task)?;
            }
        }
        Ok(router)
    }
    /// All configured `(task, route, provider)` entries in deterministic order.
    pub fn configured(&self) -> Vec<(String, String, Provider)> {
        let mut out = Vec::new();
        for task in TASKS {
            let Some(routes) = self.providers.get(task) else {
                continue;
            };
            for route in ["local", "remote"] {
                if let Some(provider) = routes.get(route) {
                    out.push((task.into(), route.into(), provider.clone()));
                }
            }
        }
        out
    }

    /// Route summary without credentials or key names, for status and doctor.
    pub fn describe(&self) -> Value {
        let mut tasks = serde_json::Map::new();
        for task in TASKS {
            let mut tiers = serde_json::Map::new();
            for (tier, privacy) in [("normal", 0), ("private", 1)] {
                if let Some(p) = self.selected(task, privacy, false) {
                    let mut entry = serde_json::json!({"route":if p.remote {"remote"} else {"local"},
                        "protocol":p.protocol().name(),"model":p.model});
                    if p.prompt_profile() != PromptProfile::Standard {
                        entry["prompt_profile"] = serde_json::json!(p.prompt_profile().name());
                    }
                    if p.reflect {
                        entry["reflect"] = serde_json::json!(true);
                    }
                    tiers.insert(tier.into(), entry);
                }
            }
            if !tiers.is_empty() {
                tasks.insert(task.into(), Value::Object(tiers));
            }
        }
        Value::Object(tasks)
    }
    pub fn selected(&self, task: &str, privacy: i64, local_only: bool) -> Option<&Provider> {
        if !matches!(privacy, 0 | 1) {
            return None;
        }
        let routes = self.providers.get(task)?;
        if privacy == 0
            && !local_only
            && self.remote_tasks.contains(task)
            && let Some(remote) = routes.get("remote")
        {
            return Some(remote);
        }
        routes.get("local")
    }
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }
    pub fn revoked(&self) -> bool {
        if self.revoked.load(Ordering::Acquire) {
            return true;
        }
        if let Some(grant) = &self.grant
            && !matches!(grant.current(), Ok(true))
        {
            self.revoke();
        }
        self.revoked.load(Ordering::Acquire)
    }
}

fn read_limited(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(INVALID.into());
    }
    Ok(data)
}

/// A desktop endpoint. `key_env` names an environment variable, never a key.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    base_url: String,
    model: String,
    #[serde(default)]
    key_env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol: Option<Protocol>,
    #[serde(
        default,
        alias = "timeout_secs",
        skip_serializing_if = "Option::is_none"
    )]
    timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query_timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_schema: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retries: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_alive: Option<KeepAlive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    num_ctx: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_profile: Option<PromptProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reflect: Option<bool>,
}

/// Per-task override in `routes`. A remote override needs its own consent;
/// its optional `local` route serves Private (and is never remote).
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskRoute {
    mode: String,
    base_url: String,
    model: String,
    #[serde(default)]
    key_env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol: Option<Protocol>,
    #[serde(
        default,
        alias = "timeout_secs",
        skip_serializing_if = "Option::is_none"
    )]
    timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query_timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_schema: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retries: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_alive: Option<KeepAlive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    num_ctx: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_profile: Option<PromptProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reflect: Option<bool>,
    #[serde(default)]
    consent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<Route>,
}

struct EndpointSpec<'a> {
    base_url: &'a str,
    model: &'a str,
    key_env: &'a str,
    protocol: Option<Protocol>,
    timeout: Option<f64>,
    query_timeout: Option<f64>,
    json_mode: Option<bool>,
    json_schema: Option<bool>,
    thinking: Option<bool>,
    max_tokens: Option<u32>,
    temperature: Option<f64>,
    retries: Option<u8>,
    keep_alive: Option<KeepAlive>,
    num_ctx: Option<u32>,
    prompt_profile: Option<PromptProfile>,
    reflect: Option<bool>,
    remote: bool,
}

fn endpoint(spec: EndpointSpec<'_>, task: &str) -> Result<Provider> {
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^https?://[a-zA-Z0-9.\[\]:_-]+(?:/[a-zA-Z0-9._~/-]*)?$").unwrap()
    });
    if !URL.is_match(spec.base_url) || credential_signal(spec.key_env) {
        return Err(INVALID.into());
    }
    let provider = Provider {
        base_url: spec.base_url.into(),
        model: spec.model.into(),
        key_env: (!spec.key_env.is_empty()).then(|| spec.key_env.into()),
        remote: spec.remote,
        timeout: spec.timeout,
        query_timeout: spec.query_timeout.unwrap_or_else(default_query_timeout),
        json_mode: spec.json_mode.unwrap_or(false),
        thinking: spec.thinking,
        protocol: spec.protocol,
        json_schema: spec.json_schema,
        max_tokens: spec.max_tokens,
        temperature: spec.temperature,
        retries: spec.retries,
        keep_alive: spec.keep_alive,
        num_ctx: spec.num_ctx,
        prompt_profile: spec.prompt_profile,
        reflect: spec.reflect.unwrap_or(false),
    };
    provider.validate_for(task)?;
    Ok(provider)
}

impl Route {
    fn provider(&self, task: &str, shared: bool) -> Result<Provider> {
        endpoint(
            EndpointSpec {
                base_url: &self.base_url,
                model: &self.model,
                key_env: &self.key_env,
                protocol: self.protocol,
                timeout: self.timeout,
                query_timeout: self.query_timeout,
                json_mode: self.json_mode,
                json_schema: self.json_schema,
                thinking: self.thinking,
                max_tokens: self.max_tokens,
                temperature: self.temperature,
                retries: self.retries,
                keep_alive: self.keep_alive.clone(),
                num_ctx: self.num_ctx,
                prompt_profile: self.prompt_profile,
                reflect: if shared && task != "dream" {
                    None
                } else {
                    self.reflect
                },
                remote: false,
            },
            task,
        )
    }
}

/// `None` for off; `Some(remote)` otherwise.
fn route_mode(mode: &str, consent: bool) -> Result<Option<bool>> {
    match mode {
        "off" => Ok(None),
        "local" => Ok(Some(false)),
        "remote" if consent => Ok(Some(true)),
        "remote" => Err("remote_consent_required".into()),
        _ => Err(INVALID.into()),
    }
}

impl Router {
    fn install(&mut self, task: &str, primary: Provider, local: Option<Provider>) -> Result<()> {
        let mut routes = HashMap::new();
        if primary.remote {
            self.remote_tasks.insert(task.into());
            if let Some(local) = local {
                routes.insert("local".into(), local);
            }
            routes.insert("remote".into(), primary);
        } else if local.is_some() {
            // A Private fallback only makes sense next to a remote route.
            return Err(INVALID.into());
        } else {
            routes.insert("local".into(), primary);
        }
        self.providers.insert(task.into(), routes);
        Ok(())
    }
}

/// Desktop settings. The 0.6 fields describe one route shared by micro and
/// dream. Optional 0.7 fields add hybrid routing without changing how a 0.6
/// file parses, saves or hashes:
/// - `protocol`, `timeout`/`timeout_secs`, `retries`, etc. tune the shared route;
/// - `local` is a loopback route for Private when the shared route is remote;
/// - `routes.{micro,dream,embedding,rerank}` override a task (own mode,
///   consent and optional `local` fallback).
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    mode: String,
    base_url: String,
    model: String,
    key_env: String,
    micro: bool,
    pub dream: bool,
    pub at: String,
    consent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol: Option<Protocol>,
    #[serde(
        default,
        alias = "timeout_secs",
        skip_serializing_if = "Option::is_none"
    )]
    timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query_timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_schema: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retries: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_alive: Option<KeepAlive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    num_ctx: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_profile: Option<PromptProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reflect: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<Route>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    routes: BTreeMap<String, TaskRoute>,
}

impl Settings {
    pub fn off(at: String) -> Self {
        Self {
            mode: "off".into(),
            base_url: String::new(),
            model: String::new(),
            key_env: String::new(),
            micro: false,
            dream: false,
            at,
            consent: false,
            protocol: None,
            timeout: None,
            query_timeout: None,
            json_mode: None,
            json_schema: None,
            thinking: None,
            max_tokens: None,
            temperature: None,
            retries: None,
            keep_alive: None,
            num_ctx: None,
            prompt_profile: None,
            reflect: None,
            local: None,
            routes: BTreeMap::new(),
        }
    }
    pub fn checked(input: &Value) -> Result<(Self, Router)> {
        let mut settings: Settings = serde_json::from_value(input.clone()).map_err(|_| INVALID)?;
        schedule::validate(&settings.at)?;
        let Some(remote) = route_mode(&settings.mode, settings.consent)? else {
            return Ok((Self::off(settings.at), Router::default()));
        };
        static KEY_ENV_NAME: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Z_][A-Z_0-9]{0,63}$").unwrap());
        if [&settings.base_url, &settings.model, &settings.key_env]
            .into_iter()
            .any(|s| credential_signal(s))
            || (!settings.key_env.is_empty() && !KEY_ENV_NAME.is_match(&settings.key_env))
        {
            return Err(INVALID.into());
        }
        if settings
            .routes
            .keys()
            .any(|task| !TASKS.contains(&task.as_str()))
        {
            return Err(INVALID.into());
        }
        if !remote && settings.local.is_some() {
            return Err(INVALID.into());
        }
        if let Some(local) = &settings.local {
            local.provider("dream", true)?;
        }
        let mut router = Router::default();
        for (task, enabled) in [("micro", settings.micro), ("dream", settings.dream)] {
            if settings.routes.contains_key(task) && !enabled {
                return Err(INVALID.into());
            }
            if !enabled || settings.routes.contains_key(task) {
                continue;
            }
            let primary = endpoint(
                EndpointSpec {
                    base_url: &settings.base_url,
                    model: &settings.model,
                    key_env: &settings.key_env,
                    protocol: settings.protocol,
                    timeout: settings.timeout,
                    query_timeout: settings.query_timeout,
                    json_mode: settings.json_mode,
                    json_schema: settings.json_schema,
                    thinking: settings.thinking,
                    max_tokens: settings.max_tokens,
                    temperature: settings.temperature,
                    retries: settings.retries,
                    keep_alive: settings.keep_alive.clone(),
                    num_ctx: settings.num_ctx,
                    prompt_profile: settings.prompt_profile,
                    reflect: (task == "dream").then_some(settings.reflect).flatten(),
                    remote,
                },
                task,
            )?;
            let local = settings
                .local
                .as_ref()
                .map(|route| route.provider(task, true))
                .transpose()?;
            router.install(task, primary, local)?;
        }
        for (task, route) in &mut settings.routes {
            // Chat overrides must pick a route; their switch is micro/dream.
            let Some(task_remote) = route_mode(&route.mode, route.consent)? else {
                if matches!(task.as_str(), "micro" | "dream") {
                    return Err(INVALID.into());
                }
                continue;
            };
            let primary = endpoint(
                EndpointSpec {
                    base_url: &route.base_url,
                    model: &route.model,
                    key_env: &route.key_env,
                    protocol: route.protocol,
                    timeout: route.timeout,
                    query_timeout: route.query_timeout,
                    json_mode: route.json_mode,
                    json_schema: route.json_schema,
                    thinking: route.thinking,
                    max_tokens: route.max_tokens,
                    temperature: route.temperature,
                    retries: route.retries,
                    keep_alive: route.keep_alive.clone(),
                    num_ctx: route.num_ctx,
                    prompt_profile: route.prompt_profile,
                    reflect: route.reflect,
                    remote: task_remote,
                },
                task,
            )?;
            let (fallback, shared) = match route.local.as_ref() {
                Some(local) => (Some(local), false),
                None if task_remote && matches!(task.as_str(), "micro" | "dream") => {
                    (settings.local.as_ref(), true)
                }
                None => (None, false),
            };
            let local = fallback.map(|r| r.provider(task, shared)).transpose()?;
            router.install(task, primary, local)?;
            route.consent = task_remote;
        }
        settings.routes.retain(|_, route| route.mode != "off");
        if router.providers.is_empty() {
            return Err("model_task_required".into());
        }
        settings.consent = remote;
        Ok((settings, router))
    }
    /// Status view: the saved settings without consent markers.
    pub fn public(&self) -> Result<Value> {
        let mut config = serde_json::to_value(self)?;
        let fields = config.as_object_mut().ok_or(INVALID)?;
        fields.remove("consent");
        if let Some(Value::Object(routes)) = fields.get_mut("routes") {
            for route in routes.values_mut() {
                if let Some(route) = route.as_object_mut() {
                    route.remove("consent");
                }
            }
        }
        Ok(config)
    }
    pub fn load(ledger: &Ledger) -> Result<Option<(Self, Router)>> {
        let Some(raw) = desktop_file(ledger)? else {
            return Ok(None);
        };
        let (settings, mut router) = Self::checked(&serde_json::from_slice(&raw)?)?;
        let digest: [u8; 32] = Sha256::digest(&raw).into();
        DesktopGrant::initialize(ledger, Some(digest))?;
        let revision = ledger
            .read(|db| {
                Ok(db
                    .query_row(
                        "SELECT revision FROM desktop_grant WHERE singleton=1 AND digest=?",
                        [digest],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?)
            })?
            .ok_or(INVALID)?;
        router.grant = (!router.providers.is_empty()).then(|| DesktopGrant {
            ledger: ledger.clone(),
            revision,
            digest,
        });
        Ok(Some((settings, router)))
    }
    pub fn save(&self, ledger: &Ledger, router: &mut Router) -> Result<()> {
        let path = ledger.root.join(FILE);
        if path.symlink_metadata().is_ok() {
            verify_private_file(&path)?;
        }
        DesktopGrant::initialize(ledger, None)?;
        let raw = serde_json::to_vec(self)?;
        if raw.len() > DESKTOP_LIMIT {
            return Err(INVALID.into());
        }
        let grant = DesktopGrant {
            ledger: ledger.clone(),
            revision: id(),
            digest: Sha256::digest(&raw).into(),
        };
        // A failed replacement rolls back the schedule. If COMMIT fails after
        // replacement, the file no longer matches the last committed digest.
        ledger.write(|db| {
            if self.dream {
                schedule::set(db, Some(&self.at), schedule::local_time())?;
            }
            db.execute(
                "INSERT OR REPLACE INTO desktop_grant VALUES(1,?,?)",
                params![grant.revision, grant.digest],
            )?;
            write_private(&path, &raw)
        })?;
        router.grant = (!router.providers.is_empty()).then_some(grant);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn remote_grants_are_specific_to_task_and_normal_tier() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("models.json");
        let both = json!({"local":{"base_url":"http://[::1]:9000","model":"fixture"},
                        "remote":{"base_url":"https://synthetic.invalid","model":"fixture","remote":true}});
        fs::write(
            &path,
            json!({"providers":{"micro":both,"dream":both,"embedding":both,"rerank":both},
                              "remote_tasks":["dream","embedding","rerank"]})
            .to_string(),
        )?;
        let router = Router::from_file(&path)?;
        assert!(!router.selected("micro", 0, false).unwrap().remote);
        assert!(router.selected("dream", 0, false).unwrap().remote);
        assert!(!router.selected("embedding", 0, true).unwrap().remote);
        assert!(router.selected("rerank", 0, false).unwrap().remote);
        assert!(!router.selected("rerank", 0, true).unwrap().remote);
        for task in TASKS {
            assert!(!router.selected(task, 1, false).unwrap().remote);
            assert!(router.selected(task, 2, false).is_none());
        }
        router.revoke();
        assert!(router.revoked());
        Ok(())
    }
}
