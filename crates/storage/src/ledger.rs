use crate::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

pub const DATABASE: &str = "evernook.sqlite3";
const SCOPES: [&str; 7] = [
    "capture",
    "recall",
    "private",
    "confirm",
    "private_confirm",
    "browse",
    "browse_jobs",
];

#[derive(Clone, Debug)]
pub struct Ledger {
    pub root: PathBuf,
    pub identity: String,
}
#[derive(Clone, Debug)]
pub struct Principal {
    pub entry: String,
    pub scopes: HashSet<String>,
}

pub(crate) fn random_key() -> Result<[u8; 32]> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::from("entropy_unavailable"))?;
    Ok(bytes)
}

fn check_sidecar(path: &Path) -> Result<()> {
    // Windows can briefly deny metadata access to a WAL/SHM file being
    // unlinked by SQLite's last connection. Recheck the entire path and ACL.
    // Only an absent sidecar or a successful check allows the open to proceed.
    // Pending deletes can outlive a scheduler tick. Bound extra wait to 255 ms.
    let mut delays = [1, 2, 4, 8, 16, 32, 64, 128].into_iter();
    loop {
        match paths::check(path, false) {
            Err(e) if e.0 == "not_found" => return Ok(()),
            Err(e) if cfg!(windows) && e.0 == "local_operation_failed" => {
                let Some(ms) = delays.next() else {
                    return Err(e);
                };
                std::thread::sleep(Duration::from_millis(ms));
            }
            result => return result,
        }
    }
}

fn connect(root: &Path) -> Result<Connection> {
    paths::check(root, true)?;
    let path = root.join(DATABASE);
    paths::check(&path, false)?;
    for name in [
        "evernook.sqlite3-wal",
        "evernook.sqlite3-shm",
        "evernook.sqlite3-journal",
    ] {
        check_sidecar(&root.join(name))?;
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY;")?;
    Ok(conn)
}

fn identity(db: &Connection) -> Result<String> {
    if db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? != 1
        || db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))? != 0x45564e4b
    {
        return Err("unsupported_layout".into());
    }
    db.query_row("SELECT identity FROM ledger WHERE length(fingerprint_key)=32 AND (SELECT count(*) FROM ledger)=1",[],|r| r.get(0)).map_err(|_|"unsupported_layout".into())
}

fn install(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("extensions.sql"))?;
    if !db.table_exists(None, "action_facts")? {
        db.execute_batch(
            "CREATE TABLE action_facts(
            item TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE, fact TEXT NOT NULL,
            PRIMARY KEY(item,fact));
            INSERT OR IGNORE INTO action_facts
            SELECT a.id,f.id FROM memories a JOIN refs ar ON ar.memory=a.id
            JOIN refs fr ON fr.evidence=ar.evidence AND ar.start<fr.end AND fr.start<ar.end
            JOIN memories f ON f.id=fr.memory WHERE a.kind IN ('active','care')
            AND f.kind='fact' AND f.state='active' AND f.privacy<=a.privacy;",
        )?;
    }
    Ok(())
}

impl Ledger {
    pub fn create(root: impl AsRef<Path>) -> Result<Self> {
        let root = external(root.as_ref())?;
        provision_private_directory(&root)?;
        drop(create_private_file(&root.join(DATABASE))?);
        let mut db = connect(&root)?;
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("schema.sql"))?;
        install(&tx)?;
        let identity = id();
        tx.execute(
            "INSERT INTO ledger VALUES(?,?)",
            params![identity, random_key()?],
        )?;
        tx.commit()?;
        Ok(Self { root, identity })
    }
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = external(root.as_ref())?;
        if !root.join(DATABASE).is_file() {
            return Err("unsupported_layout".into());
        }
        let mut db = connect(&root)?;
        let identity = identity(&db).map_err(|_| Error::from("unsupported_layout"))?;
        let installed: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN
            ('catalog_generation','catalog_memory_order','memory_topics','evidence_clock',
             'run_attempts_job','dream_schedule','job_outcomes','dream_merges','micro_processed',
             'micro_progress','dream_partitions','run_memory_exposure','action_facts',
             'recall_heat','view_exports','evidence_user_occurred')",
            [],
            |r| r.get(0),
        )?;
        if installed != 16 {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            install(&tx)?;
            tx.commit()?;
        }
        Ok(Self { root, identity })
    }
    fn transaction<T>(
        &self,
        write: bool,
        deferred: bool,
        f: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let mut db = connect(&self.root)?;
        if !write {
            db.execute_batch("PRAGMA query_only=ON;")?;
        }
        let tx = db.transaction_with_behavior(if deferred {
            TransactionBehavior::Deferred
        } else {
            TransactionBehavior::Immediate
        })?;
        if identity(&tx)? != self.identity {
            return Err("ledger_changed".into());
        }
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.transaction(false, true, f)
    }
    pub fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.transaction(true, false, f)
    }
    pub fn deferred<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.transaction(true, true, f)
    }
    pub fn pair(&self, entry: &str, scopes: &[&str]) -> Result<String> {
        self.write(|db| pair_in(db, entry, scopes))
    }
}

pub fn pair_in(db: &Connection, entry: &str, scopes: &[&str]) -> Result<String> {
    identifier(entry)?;
    let mut s: BTreeSet<&str> = scopes.iter().copied().collect();
    if s.is_empty()
        || s.iter().any(|x| !SCOPES.contains(x))
        || s.contains("private") && !(s.contains("recall") || s.contains("browse"))
        || s.contains("browse_jobs") && !s.contains("browse")
        || s.contains("browse")
            && s.iter()
                .any(|x| !matches!(*x, "browse" | "private" | "browse_jobs"))
    {
        return Err("invalid_scopes".into());
    }
    if (s.contains("confirm") || s.contains("private_confirm")) && s.len() != 1 {
        return Err("confirmation_identity_required".into());
    }
    if s.contains("private_confirm") {
        s.insert("confirm");
    }
    let token = URL_SAFE_NO_PAD.encode(random_key()?);
    db.execute("INSERT INTO clients VALUES(?,?,?,?) ON CONFLICT(entry) DO UPDATE SET token_hash=excluded.token_hash,scopes=excluded.scopes,rpc_key=excluded.rpc_key",params![token_hash(&token),entry,serde_json::to_string(&s)?,shared_key(&token)])?;
    Ok(token)
}
pub fn authorize(db: &Connection, token: &str, scope: &str) -> Result<Principal> {
    bounded_text(token, 128, false)?;
    let (entry, s): (String, String) = db
        .query_row(
            "SELECT entry,scopes FROM clients WHERE token_hash=?",
            [token_hash(token)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or("permission_denied")?;
    let scopes: HashSet<String> = serde_json::from_str(&s)?;
    if !scopes.contains(scope) {
        return Err("permission_denied".into());
    }
    Ok(Principal { entry, scopes })
}
pub fn canonical(value: &Value) -> Result<Vec<u8>> {
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    Ok(serde_json::to_vec(&sorted)?)
}
pub fn fingerprint(db: &Connection, value: &Value) -> Result<Vec<u8>> {
    let key: Vec<u8> = db.query_row("SELECT fingerprint_key FROM ledger", [], |r| r.get(0))?;
    Ok(mac(&key, &canonical(value)?).to_vec())
}

/// Opening a session schedules idle work. An explicit completion can bring
/// the job forward but must not restart a finished or currently due snapshot.
pub fn schedule_micro(
    db: &Connection,
    entry: &str,
    session: &str,
    branch: &str,
    at: &str,
    idle: bool,
) -> Result<String> {
    use chrono::{DateTime, SecondsFormat, TimeDelta};
    use sha2::{Digest, Sha256};
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&[entry, session, branch])?)
    );
    let job = format!("micro:{}", &digest[..40]);
    let due = if idle {
        DateTime::parse_from_rfc3339(at)
            .ok()
            .and_then(|t| t.checked_add_signed(TimeDelta::minutes(3)))
            .ok_or("invalid_timestamp")?
            .to_utc()
            .to_rfc3339_opts(SecondsFormat::Micros, false)
    } else {
        at.to_string()
    };
    let cutoff:String=db.query_row("SELECT max(recorded) FROM evidence WHERE entry=? AND session=? AND branch=? AND privacy<2",[entry,session,branch],|r|r.get::<_,Option<String>>(0))?.ok_or("session_empty")?;
    db.execute("INSERT INTO jobs (id,kind,entry,session,branch,due,cutoff) VALUES (?,'micro',?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET due=excluded.due,cutoff=excluded.cutoff,finished=NULL,
        failures=0,retry=NULL,lease=NULL,lease_until=NULL
        WHERE ? OR jobs.cutoff<>excluded.cutoff OR (jobs.finished IS NULL AND jobs.due>excluded.due)",
        params![job,entry,session,branch,due,cutoff,idle])?;
    Ok(job)
}
