//! A file can describe several routes. Selecting a remote route also requires
//! an independent grant for that specific task.
use crate::schedule;
use evernook_storage::{
    Ledger, Result, bounded_text, credential_signal, id, verify_private_file, write_private,
};
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    net::IpAddr,
    path::Path,
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

const TASKS: [&str; 3] = ["micro", "dream", "embedding"];
const INVALID: &str = "invalid_provider_config";
const FILE: &str = "desktop-models.json";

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
    Ok(Some(read_limited(&path, 8192)?))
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

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Provider {
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub remote: bool,
    pub key_env: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout: f64,
    #[serde(default)]
    pub json_mode: bool,
    pub thinking: Option<bool>,
    #[serde(default = "default_query_timeout")]
    pub query_timeout: f64,
}

fn default_timeout() -> f64 {
    12.
}
fn default_query_timeout() -> f64 {
    1.
}

impl Provider {
    fn validate(&self) -> Result<()> {
        static NAME: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Z_][A-Z_0-9]{0,63}$").unwrap());
        bounded_text(&self.base_url, 2048, false).map_err(|_| INVALID)?;
        bounded_text(&self.model, 256, false).map_err(|_| INVALID)?;
        if !(0.25..=120.).contains(&self.timeout)
            || !(0.25..=3.).contains(&self.query_timeout)
            || self
                .key_env
                .as_ref()
                .is_some_and(|name| !NAME.is_match(name))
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
        for routes in router.providers.values() {
            for (route, provider) in routes {
                if route != if provider.remote { "remote" } else { "local" } {
                    return Err(INVALID.into());
                }
                provider.validate()?;
            }
        }
        Ok(router)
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
        }
    }
    pub fn checked(input: &Value) -> Result<(Self, Router)> {
        let mut settings: Settings = serde_json::from_value(input.clone()).map_err(|_| INVALID)?;
        schedule::validate(&settings.at)?;
        let remote = match settings.mode.as_str() {
            "off" => return Ok((Self::off(settings.at), Router::default())),
            "local" => false,
            "remote" if settings.consent => true,
            "remote" => return Err("remote_consent_required".into()),
            _ => return Err(INVALID.into()),
        };
        if !(settings.micro || settings.dream) {
            return Err("model_task_required".into());
        }
        static URL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^https?://[a-zA-Z0-9.\[\]:_-]+(?:/[a-zA-Z0-9._~/-]*)?$").unwrap()
        });
        if !URL.is_match(&settings.base_url) || credential_signal(&settings.key_env) {
            return Err(INVALID.into());
        }
        let provider = Provider {
            base_url: settings.base_url.clone(),
            model: settings.model.clone(),
            key_env: (!settings.key_env.is_empty()).then(|| settings.key_env.clone()),
            remote,
            timeout: default_timeout(),
            query_timeout: default_query_timeout(),
            json_mode: false,
            thinking: None,
        };
        provider.validate()?;
        let mut router = Router::default();
        for (task, enabled) in [("micro", settings.micro), ("dream", settings.dream)] {
            if enabled {
                router.providers.insert(
                    task.into(),
                    HashMap::from([(settings.mode.clone(), provider.clone())]),
                );
                if remote {
                    router.remote_tasks.insert(task.into());
                }
            }
        }
        settings.consent = remote;
        Ok((settings, router))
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
            json!({"providers":{"micro":both,"dream":both,"embedding":both},
                              "remote_tasks":["dream","embedding"]})
            .to_string(),
        )?;
        let router = Router::from_file(&path)?;
        assert!(!router.selected("micro", 0, false).unwrap().remote);
        assert!(router.selected("dream", 0, false).unwrap().remote);
        assert!(!router.selected("embedding", 0, true).unwrap().remote);
        for task in TASKS {
            assert!(!router.selected(task, 1, false).unwrap().remote);
            assert!(router.selected(task, 2, false).is_none());
        }
        router.revoke();
        assert!(router.revoked());
        Ok(())
    }
}
