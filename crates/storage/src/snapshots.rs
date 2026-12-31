//! Portable v1 snapshots. Copy under one read snapshot and publish encrypted
//! bytes without replacing existing files. Restores fork the change journal.
use crate::{
    vault::{salt, unwrap_box, wrap, wrapper},
    *,
};
use rusqlite::{
    Connection, MAIN_DB, OpenFlags,
    backup::{Backup, StepResult},
};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

const MAGIC: &[u8] = b"EverNook snapshot\0\x01";
const MAX_BYTES: usize = 128 * 1024 * 1024;

pub fn backup(book: &Ledger, destination: &Path, password: &str) -> Result<()> {
    backup_inner(&book.root, Some(&book.identity), destination, password)
}

/// Back up any supported on-disk layout without upgrading the source ledger.
/// Restoring a legacy snapshot upgrades only the newly created destination.
pub fn backup_readonly(root: &Path, destination: &Path, password: &str) -> Result<()> {
    backup_inner(root, None, destination, password)
}

fn backup_inner(
    root: &Path,
    expected_identity: Option<&str>,
    destination: &Path,
    password: &str,
) -> Result<()> {
    let path = external(destination)?;
    if path.try_exists()? {
        return Err("snapshot_exists".into());
    }
    let salt = salt()?;
    let cipher = wrapper(password, &salt)?;
    let mut temp = Connection::open_in_memory()?;
    Ledger::read_without_migration(root, |db, identity| {
        if expected_identity.is_some_and(|expected| expected != identity) {
            return Err("ledger_changed".into());
        }
        let size: i64 = db.query_row(
            "SELECT page_count*page_size FROM pragma_page_count,pragma_page_size",
            [],
            |r| r.get(0),
        )?;
        if size > MAX_BYTES as i64 {
            return Err("snapshot_too_large".into());
        }
        let copy = Backup::new(db, &mut temp)?;
        if !matches!(copy.step(-1)?, StepResult::Done) {
            return Err("storage_unavailable".into());
        }
        Ok(())
    })?;
    let plain = temp.serialize(MAIN_DB)?;
    if plain.len() > MAX_BYTES {
        return Err("snapshot_too_large".into());
    }
    let encrypted = wrap(&cipher, &plain)?;
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let dir = path.parent().ok_or("unsafe_runtime_path")?;
    let pending = dir.join(format!(".{}.enk", id()));
    let mut file = opts.create_new(true).write(true).open(&pending)?;
    let result = (|| -> Result<()> {
        file.write_all(MAGIC)?;
        file.write_all(&salt)?;
        file.write_all(&encrypted)?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&pending, &path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Error::from("snapshot_exists")
            } else {
                e.into()
            }
        })?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    fs::remove_file(pending)?;
    result
}

fn prepare(scratch: &Path, plain: &[u8]) -> Result<()> {
    let mut file = create_private_file(scratch)?;
    file.write_all(plain)?;
    file.sync_all()?;
    drop(file);
    let db = Connection::open_with_flags(
        scratch,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON;")?;
    if db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))?
        != migrations::APPLICATION_ID
        || !migrations::is_supported_version(migrations::schema_version(&db)?)
        || db.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? != "ok"
        || db.prepare("PRAGMA foreign_key_check")?.exists([])?
    {
        return Err("invalid_snapshot".into());
    }
    db.execute_batch("PRAGMA journal_mode=DELETE; BEGIN IMMEDIATE; DELETE FROM clients;")?;
    if db.table_exists(None, "catalog_generation")? {
        db.execute("UPDATE catalog_generation SET key=randomblob(32)", [])?;
    }
    db.execute_batch("COMMIT; PRAGMA journal_mode=WAL;")?;
    db.close().map_err(|(_, err)| Error::from(err))?;
    Ok(())
}

pub fn restore(snapshot: &Path, root: &Path, password: &str) -> Result<Ledger> {
    let root = external(root)?;
    let path = external(snapshot)?;
    let mut file = File::open(path)?;
    let mut header = [0; MAGIC.len()];
    let mut salt = [0; 16];
    if file.read_exact(&mut header).is_err()
        || header != MAGIC
        || file.read_exact(&mut salt).is_err()
    {
        return Err("invalid_snapshot".into());
    }
    let mut encrypted = Vec::new();
    file.take((MAX_BYTES + 41) as u64)
        .read_to_end(&mut encrypted)?;
    if encrypted.len() > MAX_BYTES + 40 {
        return Err("snapshot_too_large".into());
    }
    let plain = unwrap_box(
        &wrapper(password, &salt)?,
        &encrypted,
        "snapshot_authentication_failed",
    )?;
    provision_private_directory(&root)?;
    let scratch = root.join(".restore.sqlite3");
    let result = (|| -> Result<Ledger> {
        prepare(&scratch, &plain)?;
        fs::rename(&scratch, root.join(DATABASE))?;
        Ledger::open(&root)
    })();
    if result.is_err() {
        // Only files from this call in the newly-created private directory.
        for name in [".restore.sqlite3", DATABASE] {
            for suffix in ["", "-journal", "-wal", "-shm"] {
                let _ = fs::remove_file(root.join(format!("{name}{suffix}")));
            }
        }
        let _ = fs::remove_dir(root);
    }
    result
}
