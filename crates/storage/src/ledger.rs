use crate::{
    migrations,
    pool::{FileKey, PoolError, PoolSlot},
    *,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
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

#[derive(Clone)]
pub struct Ledger {
    pub root: PathBuf,
    pub identity: String,
    pool: Arc<PoolSlot>,
}

impl fmt::Debug for Ledger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ledger")
            .field("root", &self.root)
            .field("identity", &self.identity)
            .field("pooled", &self.pool.is_enabled())
            .finish()
    }
}

/// Read-only ledger metadata returned by [`Ledger::inspect_readonly`] without
/// running schema migrations or opening the database for writing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerSummary {
    pub identity: String,
    pub schema_version: i64,
    pub evidence: i64,
    pub active_memories: i64,
    pub clients: i64,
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
    // A pending delete on Windows or a zero-link snapshot on Unix cannot
    // establish access. Recheck the entire path and ACL after an I/O failure,
    // never a permission verdict. Bound extra wait to 255 ms per sidecar.
    let mut delays = [1, 2, 4, 8, 16, 32, 64, 128].into_iter();
    loop {
        match paths::check(path, false) {
            Err(e) if e.0 == "not_found" => return Ok(()),
            Err(e) if e.0 == "local_operation_failed" => {
                let Some(ms) = delays.next() else {
                    return Err(e);
                };
                std::thread::sleep(Duration::from_millis(ms));
            }
            result => return result,
        }
    }
}

pub(crate) fn check_paths(root: &Path) -> Result<FileKey> {
    paths::check(root, true)?;
    let path = root.join(DATABASE);
    let file_key = paths::check_with_id(&path, false)?;
    for name in [
        "evernook.sqlite3-wal",
        "evernook.sqlite3-shm",
        "evernook.sqlite3-journal",
    ] {
        check_sidecar(&root.join(name))?;
    }
    Ok(file_key)
}

fn connect(root: &Path) -> Result<Connection> {
    check_paths(root)?;
    let path = root.join(DATABASE);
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
    if !migrations::is_supported_version(migrations::schema_version(db)?)
        || db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))?
            != migrations::APPLICATION_ID
    {
        return Err("unsupported_layout".into());
    }
    let mut stmt = db.prepare_cached(
        "SELECT identity FROM ledger WHERE length(fingerprint_key)=32 AND (SELECT count(*) FROM ledger)=1",
    )?;
    stmt.query_row([], |r| r.get(0))
        .map_err(|_| "unsupported_layout".into())
}

pub(crate) fn verify_identity(db: &Connection, expected: &str) -> Result<()> {
    if identity(db)? != expected {
        return Err("ledger_changed".into());
    }
    Ok(())
}

pub(crate) fn truncate_purge_wal(db: &Connection, expected: &str) -> Result<()> {
    verify_identity(db, expected)?;
    // A blocked checkpoint returns SQLITE_OK with busy=1 in the result row.
    // The purge is committed at this point. Retrying it must only retry cleanup.
    let busy: i64 = db.query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    if busy != 0 {
        return Err("purge_checkpoint_pending".into());
    }
    Ok(())
}

/// Return SQLite's connection-local `PRAGMA data_version` counter.
/// Useful for validating upper-layer caches against writes from other connections.
pub fn data_version(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA data_version", [], |r| r.get(0))?)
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
        migrations::init_schema(&tx)?;
        let identity = id();
        tx.execute(
            "INSERT INTO ledger VALUES(?,?)",
            params![identity, random_key()?],
        )?;
        tx.commit()?;
        Ok(Self {
            root,
            identity,
            pool: Arc::new(PoolSlot::new()),
        })
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = external(root.as_ref())?;
        if !root.join(DATABASE).is_file() {
            return Err("unsupported_layout".into());
        }
        let mut db = connect(&root)?;
        let identity = identity(&db).map_err(|_| Error::from("unsupported_layout"))?;
        migrations::ensure_current(&mut db)?;
        Ok(Self {
            root,
            identity,
            pool: Arc::new(PoolSlot::new()),
        })
    }

    /// Pin the layout check, identity and reads to a single SQLite snapshot.
    /// Keep read-only opens separate from the normal migration path.
    pub(crate) fn read_without_migration<T>(
        root: &Path,
        read: impl FnOnce(&Connection, String) -> Result<T>,
    ) -> Result<T> {
        let root = external(root)?;
        if !root.join(DATABASE).is_file() {
            return Err("unsupported_layout".into());
        }
        check_paths(&root)?;
        let path = root.join(DATABASE);
        let mut conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA query_only=ON;")?;
        let tx = conn.transaction()?;
        let identity = identity(&tx).map_err(|_| Error::from("unsupported_layout"))?;
        let result = read(&tx, identity)?;
        tx.commit()?;
        Ok(result)
    }

    /// Inspect an existing ledger in strict SQLite read-only mode without
    /// modifying the file or running schema migrations.
    pub fn inspect_readonly(root: impl AsRef<Path>) -> Result<LedgerSummary> {
        Self::read_without_migration(root.as_ref(), |db, identity| {
            Ok(LedgerSummary {
                identity,
                schema_version: migrations::schema_version(db)?,
                evidence: db.query_row(
                    "SELECT count(*) FROM evidence WHERE hidden=0",
                    [],
                    |r| r.get(0),
                )?,
                active_memories: db.query_row(
                    "SELECT count(*) FROM memories WHERE state='active'",
                    [],
                    |r| r.get(0),
                )?,
                clients: db.query_row("SELECT count(*) FROM clients", [], |r| r.get(0))?,
            })
        })
    }

    /// Open an existing ledger and enable its bounded SQLite connection pool.
    pub fn open_pooled(root: impl AsRef<Path>, max_readers: usize) -> Result<Self> {
        let ledger = Self::open(root)?;
        ledger.enable_pool(max_readers)?;
        Ok(ledger)
    }

    /// Enable (or reconfigure) pooled SQLite connections for this ledger and all
    /// clones sharing it.
    pub fn enable_pool(&self, max_readers: usize) -> Result<()> {
        self.pool.enable(&self.root, max_readers)
    }

    /// Close all pooled SQLite connections synchronously, waiting for any
    /// in-flight pooled transactions to finish so database files can be safely
    /// moved or removed (notably on Windows).
    pub fn close_pool(&self) {
        self.pool.close();
    }

    /// Report whether this ledger currently uses pooled SQLite connections.
    pub fn is_pooled(&self) -> bool {
        self.pool.is_enabled()
    }

    /// Return a monotonic version token for cache validation.
    ///
    /// When pooled, this queries SQLite `PRAGMA data_version` on a lightweight
    /// read-only monitor connection (after verifying native path permissions),
    /// returning the same token while no writes occur and advancing immediately
    /// after any in-process or cross-process commit.
    ///
    /// When unpooled, no persistent SQLite handle is retained across calls, so
    /// this verifies access and returns a fresh monotonic token (failing closed).
    pub fn data_version(&self) -> Result<u64> {
        if let Some(pool) = self.pool.get() {
            let file_key = check_paths(&self.root)?;
            match pool.data_version(file_key, &self.identity) {
                Ok(version) => return Ok(version),
                Err(PoolError::Closed(())) => {}
                Err(PoolError::Error(e)) => return Err(e),
            }
        }
        self.unpooled_transaction(false, true, |_| Ok(()))?;
        Ok(self.pool.next_version())
    }

    /// Prune older `catalog_changes` rows while keeping at least `keep_last`
    /// recent entries (and always preserving the latest `seq` watermark) per
    /// privacy ceiling.
    pub fn prune_catalog_changes(&self, keep_last: i64) -> Result<usize> {
        self.write(|db| migrations::prune_catalog_changes(db, keep_last))
    }

    /// Execute `PRAGMA wal_checkpoint(TRUNCATE)` outside any transaction so
    /// pre-purge WAL frames and overwritten main-DB pages are flushed/zeroed
    /// immediately even when pooled connections stay open.
    pub(crate) fn checkpoint_truncate(&self) -> Result<()> {
        if let Some(pool) = self.pool.get() {
            let file_key = check_paths(&self.root)?;
            match pool.checkpoint_truncate(file_key, &self.identity) {
                Ok(()) => return Ok(()),
                Err(PoolError::Closed(())) => {}
                Err(PoolError::Error(e)) => return Err(e),
            }
        }
        let db = connect(&self.root)?;
        truncate_purge_wal(&db, &self.identity)
    }

    fn unpooled_transaction<T>(
        &self,
        write: bool,
        deferred: bool,
        f: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let mut db = connect(&self.root)?;
        if !write {
            db.execute_batch("PRAGMA query_only=ON;")?;
        }
        if self.pool.is_enabled() {
            db.execute_batch("PRAGMA cache_size=-4096;")?;
        }
        let tx = db.transaction_with_behavior(if deferred {
            TransactionBehavior::Deferred
        } else {
            TransactionBehavior::Immediate
        })?;
        verify_identity(&tx, &self.identity)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if let Some(pool) = self.pool.get() {
            let file_key = check_paths(&self.root)?;
            return match pool.read(file_key, &self.identity, f) {
                Ok(val) => Ok(val),
                Err(PoolError::Closed(f)) => self.unpooled_transaction(false, true, f),
                Err(PoolError::Error(e)) => Err(e),
            };
        }
        self.unpooled_transaction(false, true, f)
    }

    pub fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if let Some(pool) = self.pool.get() {
            let file_key = check_paths(&self.root)?;
            return match pool.write(file_key, &self.identity, f) {
                Ok(val) => Ok(val),
                Err(PoolError::Closed(f)) => self.unpooled_transaction(true, false, f),
                Err(PoolError::Error(e)) => Err(e),
            };
        }
        self.unpooled_transaction(true, false, f)
    }

    pub fn deferred<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        // Keep optimistic WAL snapshot transactions independent of the pooled
        // writer mutex so background job preparation never blocks foreground writes.
        self.unpooled_transaction(true, true, f)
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
