//! Bounded SQLite connection pool for long-lived `Ledger` services.
//!
//! Keeps `Ledger::open()` unpooled by default so short-lived CLI commands and
//! file-replacement tests keep zero open handles between transactions. Pooled
//! mode maintains up to `max_readers` lazy read-only connections, 1 serialized
//! writer connection, and 1 lazy lightweight version-monitor connection.
use crate::{
    DATABASE, Error, Result,
    ledger::{check_paths, verify_identity},
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

pub const DEFAULT_POOL_READERS: usize = 4;
const MAX_POOL_READERS: usize = 16;
const POOL_STMT_CACHE_CAPACITY: usize = 128;

pub(crate) type FileKey = (u64, u64);

struct PooledConn {
    conn: Connection,
    file_key: FileKey,
}

struct ReaderPoolState {
    idle: Vec<PooledConn>,
    active: usize,
    closed: bool,
}

struct WriterState {
    conn: Option<PooledConn>,
    closed: bool,
}

struct MonitorState {
    conn: Option<PooledConn>,
    last_dv: Option<i64>,
    observed: u64,
    closed: bool,
}

pub(crate) enum PoolError<F> {
    Closed(F),
    Error(Error),
}

pub(crate) struct ConnectionPool {
    root: PathBuf,
    max_readers: usize,
    readers_state: Mutex<ReaderPoolState>,
    readers_cv: Condvar,
    writer: Mutex<WriterState>,
    monitor: Mutex<MonitorState>,
    version_counter: Arc<AtomicU64>,
}

struct ReaderGuard<'a> {
    pool: &'a ConnectionPool,
    conn: Option<PooledConn>,
}

impl Drop for ReaderGuard<'_> {
    fn drop(&mut self) {
        let mut reusable = None;
        if !std::thread::panicking()
            && let Some(pc) = self.conn.take()
            && (pc.conn.is_autocommit()
                || (pc.conn.execute_batch("ROLLBACK;").is_ok() && pc.conn.is_autocommit()))
        {
            reusable = Some(pc);
        }
        // Drop any non-reusable connection before releasing the active slot so
        // `close()` never returns while a Windows file handle is still closing.
        let mut state = self
            .pool
            .readers_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if state.closed {
            // Drop inside shutdown path before decrementing `active` so `close()`
            // observes zero live SQLite handles upon waking.
            drop(reusable);
            state.active -= 1;
            self.pool.readers_cv.notify_all();
        } else {
            if let Some(pc) = reusable {
                state.idle.push(pc);
            }
            state.active -= 1;
            self.pool.readers_cv.notify_one();
        }
    }
}

fn open_connection(root: &Path, pragmas: &str, stmt_cache: usize) -> Result<Connection> {
    let path = root.join(DATABASE);
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.set_prepared_statement_cache_capacity(stmt_cache);
    conn.execute_batch(pragmas)?;
    Ok(conn)
}

fn open_pooled_reader(root: &Path, file_key: FileKey) -> Result<PooledConn> {
    let conn = open_connection(
        root,
        "PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-4096; PRAGMA query_only=ON;",
        POOL_STMT_CACHE_CAPACITY,
    )?;
    Ok(PooledConn { conn, file_key })
}

fn open_pooled_writer(root: &Path, file_key: FileKey) -> Result<PooledConn> {
    let conn = open_connection(
        root,
        "PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-4096;",
        POOL_STMT_CACHE_CAPACITY,
    )?;
    Ok(PooledConn { conn, file_key })
}

fn open_pooled_monitor(root: &Path, file_key: FileKey) -> Result<PooledConn> {
    let conn = open_connection(
        root,
        "PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-64; PRAGMA query_only=ON;",
        8,
    )?;
    Ok(PooledConn { conn, file_key })
}

impl ConnectionPool {
    fn new(root: PathBuf, max_readers: usize, version_counter: Arc<AtomicU64>) -> Self {
        Self {
            root,
            max_readers: max_readers.clamp(1, MAX_POOL_READERS),
            readers_state: Mutex::new(ReaderPoolState {
                idle: Vec::new(),
                active: 0,
                closed: false,
            }),
            readers_cv: Condvar::new(),
            writer: Mutex::new(WriterState {
                conn: None,
                closed: false,
            }),
            monitor: Mutex::new(MonitorState {
                conn: None,
                last_dv: None,
                observed: 0,
                closed: false,
            }),
            version_counter,
        }
    }

    pub(crate) fn read<T, F>(
        &self,
        file_key: FileKey,
        expected_identity: &str,
        f: F,
    ) -> std::result::Result<T, PoolError<F>>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let maybe_conn = {
            let mut state = self.readers_state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.closed {
                    return Err(PoolError::Closed(f));
                }
                if let Some(conn) = state.idle.pop() {
                    state.active += 1;
                    break Some(conn);
                }
                if state.active < self.max_readers {
                    state.active += 1;
                    break None;
                }
                state = self
                    .readers_cv
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };

        // Construct guard immediately so any early return or panic releases the slot.
        let mut guard = ReaderGuard {
            pool: self,
            conn: None,
        };
        let pc = match maybe_conn {
            Some(pc) if pc.file_key == file_key && pc.conn.is_autocommit() => pc,
            stale => {
                drop(stale);
                open_pooled_reader(&self.root, file_key).map_err(PoolError::Error)?
            }
        };
        guard.conn = Some(pc);

        let conn = &mut guard.conn.as_mut().expect("checked out connection").conn;
        let result = (|| -> Result<T> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            verify_identity(&tx, expected_identity)?;
            let out = f(&tx)?;
            tx.commit()?;
            Ok(out)
        })();
        result.map_err(PoolError::Error)
    }

    pub(crate) fn write<T, F>(
        &self,
        file_key: FileKey,
        expected_identity: &str,
        f: F,
    ) -> std::result::Result<T, PoolError<F>>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return Err(PoolError::Closed(f));
        }
        // Take the connection out before running `f` so a panic drops it instead
        // of leaving a dirty transaction in the slot.
        let mut pc = match guard.conn.take() {
            Some(pc) if pc.file_key == file_key && pc.conn.is_autocommit() => pc,
            stale => {
                drop(stale);
                open_pooled_writer(&self.root, file_key).map_err(PoolError::Error)?
            }
        };
        let result = (|| -> Result<T> {
            let tx = pc
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            verify_identity(&tx, expected_identity)?;
            let out = f(&tx)?;
            tx.commit()?;
            Ok(out)
        })();
        if pc.conn.is_autocommit()
            || (pc.conn.execute_batch("ROLLBACK;").is_ok() && pc.conn.is_autocommit())
        {
            guard.conn = Some(pc);
        }
        result.map_err(PoolError::Error)
    }

    pub(crate) fn checkpoint_truncate(
        &self,
        file_key: FileKey,
        expected_identity: &str,
    ) -> std::result::Result<(), PoolError<()>> {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return Err(PoolError::Closed(()));
        }
        let pc = match guard.conn.take() {
            Some(pc) if pc.file_key == file_key && pc.conn.is_autocommit() => pc,
            stale => {
                drop(stale);
                open_pooled_writer(&self.root, file_key).map_err(PoolError::Error)?
            }
        };
        let result = (|| -> Result<()> {
            verify_identity(&pc.conn, expected_identity)?;
            pc.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            Ok(())
        })();
        if pc.conn.is_autocommit() {
            guard.conn = Some(pc);
        }
        result.map_err(PoolError::Error)
    }

    pub(crate) fn data_version(
        &self,
        file_key: FileKey,
        expected_identity: &str,
    ) -> std::result::Result<u64, PoolError<()>> {
        let mut guard = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return Err(PoolError::Closed(()));
        }
        let pc = match guard.conn.take() {
            Some(pc) if pc.file_key == file_key && pc.conn.is_autocommit() => pc,
            stale => {
                drop(stale);
                guard.last_dv = None;
                open_pooled_monitor(&self.root, file_key).map_err(PoolError::Error)?
            }
        };
        let result = (|| -> Result<(i64, bool)> {
            let dv: i64 = pc.conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
            let changed = guard.last_dv != Some(dv);
            if changed {
                verify_identity(&pc.conn, expected_identity)?;
            }
            Ok((dv, changed))
        })();
        if pc.conn.is_autocommit() {
            guard.conn = Some(pc);
        }
        let (dv, changed) = result.map_err(PoolError::Error)?;
        if changed {
            guard.last_dv = Some(dv);
            guard.observed = self.version_counter.fetch_add(1, Ordering::AcqRel) + 1;
        }
        Ok(guard.observed)
    }

    pub(crate) fn close(&self) {
        let idle = {
            let mut state = self.readers_state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            let idle = std::mem::take(&mut state.idle);
            self.readers_cv.notify_all();
            idle
        };
        drop(idle);
        {
            let mut state = self.readers_state.lock().unwrap_or_else(|e| e.into_inner());
            while state.active > 0 {
                state = self
                    .readers_cv
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
        let writer = {
            let mut state = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.conn.take()
        };
        drop(writer);
        let monitor = {
            let mut state = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.conn.take()
        };
        drop(monitor);
        self.version_counter.fetch_add(1, Ordering::AcqRel);
    }
}

pub(crate) struct PoolSlot {
    active: RwLock<Option<Arc<ConnectionPool>>>,
    version_counter: Arc<AtomicU64>,
}

impl PoolSlot {
    pub(crate) fn new() -> Self {
        Self {
            active: RwLock::new(None),
            version_counter: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn get(&self) -> Option<Arc<ConnectionPool>> {
        self.active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.active
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(crate) fn enable(&self, root: &Path, max_readers: usize) -> Result<()> {
        check_paths(root)?;
        let pool = Arc::new(ConnectionPool::new(
            root.to_path_buf(),
            max_readers,
            Arc::clone(&self.version_counter),
        ));
        let previous = {
            let mut slot = self.active.write().unwrap_or_else(|e| e.into_inner());
            slot.replace(pool)
        };
        if let Some(old) = previous {
            old.close();
        }
        self.version_counter.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    pub(crate) fn close(&self) {
        let previous = {
            let mut slot = self.active.write().unwrap_or_else(|e| e.into_inner());
            slot.take()
        };
        if let Some(old) = previous {
            old.close();
        }
    }

    pub(crate) fn next_version(&self) -> u64 {
        self.version_counter.fetch_add(1, Ordering::AcqRel) + 1
    }
}
