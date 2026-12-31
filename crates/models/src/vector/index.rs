//! Keep SQLite embeddings authoritative; `.usearch` files are rebuildable
//! derived artifacts. Only restore bytes we published, after checking the
//! local file's permissions, size, purge epoch and digest.
//!
//! Snapshot metadata (scalar kind, dimensions, key set and removal churn)
//! lives beside the digest, so a tick can patch the live graph incrementally
//! and any kind/dimension mismatch or heavy churn triggers a clean rebuild.
//!
//! Note on Windows file locking: USearch's `Index::view(path)` opens files via
//! `CreateFileA(..., FILE_SHARE_READ, ...)` without `FILE_SHARE_DELETE`, which
//! prevents `crates/storage/src/removal.rs` from unlinking `ann-*.usearch` on
//! purge while an index is cached. We instead stream directly from/to verified
//! private files via `Index::load` / `Index::save` (falling back to
//! `view_from_buffer` on non-ASCII Windows paths), eliminating the 2× heap
//! copy peak while holding zero OS file handles across calls.
use super::{LIMIT, LOG, Space, check_epoch, purge_epoch, simd};
use crate::embeddings::{MAX_DIMS, decode_normalized_into, normalize_in_place};
use evernook_storage::{Ledger, Result, create_private_file, id, verify_private_file};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};
use usearch::{Index, IndexOptions, MetricKind, ScalarKind};

const FAILED: &str = "ann_unavailable";
const SPACE_CHANGED: &str = "embedding_space_changed";
const MAX_SIZE: u64 = (LIMIT * (MAX_DIMS * 4 + 1024) + 65536) as u64;
const NEIGHBORS: usize = 12;
// Never matches the `ann-<sha256>.usearch` names removed by purge, and only
// ever exists inside a ledger write transaction (see `publish_file`).
const TEMP_PREFIX: &str = ".ann-";
const TEMP_SUFFIX: &str = ".tmp";

/// HNSW storage precision. SQLite `ann_embeddings` always stays float32.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Quantization {
    F32,
    #[default]
    F16,
    I8,
}

impl Quantization {
    pub fn parse(name: &str) -> Result<Self> {
        if name.eq_ignore_ascii_case("f32") {
            Ok(Self::F32)
        } else if name.eq_ignore_ascii_case("f16") {
            Ok(Self::F16)
        } else if name.eq_ignore_ascii_case("i8") {
            Ok(Self::I8)
        } else {
            Err("invalid_quantization".into())
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::F32 => "f32",
            Self::F16 => "f16",
            Self::I8 => "i8",
        }
    }

    fn scalar(self) -> ScalarKind {
        match self {
            Self::F32 => ScalarKind::F32,
            Self::F16 => ScalarKind::F16,
            Self::I8 => ScalarKind::I8,
        }
    }

    fn from_scalar(kind: ScalarKind) -> Option<Self> {
        [Self::F32, Self::F16, Self::I8]
            .into_iter()
            .find(|q| q.scalar() == kind)
    }
}

fn has_column(db: &Connection, table: &str, col: &str) -> Result<bool> {
    let sql = format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name=?");
    Ok(db.prepare(&sql)?.exists([col])?)
}

fn has_metadata(db: &Connection) -> Result<bool> {
    Ok(has_column(db, "ann_snapshots", "quant")?
        && has_column(db, "ann_snapshots", "dims")?
        && has_column(db, "ann_snapshots", "keys")?
        && has_column(db, "ann_snapshots", "churn")?)
}

pub fn has_schema(db: &Connection) -> Result<bool> {
    Ok(db.table_exists(None, "ann_embeddings")?
        && db.table_exists(None, "ann_snapshots")?
        && has_metadata(db)?)
}

/// Ensure ANN tables and snapshot metadata columns exist, upgrading ledgers
/// created by older releases in place. Legacy rows without metadata stay
/// searchable after digest verification and are rebuilt on the next tick.
pub fn ensure_schema(db: &Connection) -> Result<()> {
    db.execute_batch(LOG)?;
    for (col, ddl) in [
        ("quant", "ALTER TABLE ann_snapshots ADD COLUMN quant TEXT"),
        ("dims", "ALTER TABLE ann_snapshots ADD COLUMN dims INTEGER"),
        ("keys", "ALTER TABLE ann_snapshots ADD COLUMN keys BLOB"),
        (
            "churn",
            "ALTER TABLE ann_snapshots ADD COLUMN churn INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !has_column(db, "ann_snapshots", col)? {
            db.execute_batch(ddl)?;
        }
    }
    Ok(())
}

/// Cosine distance in USearch is `1 - cos`; report cosine similarity.
pub(super) fn similarity(distance: f32) -> f32 {
    if distance.is_finite() {
        (1.0 - distance).clamp(-1.0, 1.0)
    } else {
        -1.0
    }
}

fn cached_dims(db: &Connection, space: &str) -> Result<Option<usize>> {
    let Some(bytes) = db
        .query_row(
            "SELECT length(vector) FROM ann_embeddings WHERE space=? LIMIT 1",
            [space],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    if bytes <= 0 || bytes % 4 != 0 {
        return Err(FAILED.into());
    }
    let dims = usize::try_from(bytes / 4).map_err(|_| FAILED)?;
    if !(1..=MAX_DIMS).contains(&dims) {
        return Err(FAILED.into());
    }
    Ok(Some(dims))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Stamp {
    epoch: i64,
    digest: Vec<u8>,
    modified: SystemTime,
    len: u64,
    // `None` only for snapshots published before metadata existed.
    quant: Option<Quantization>,
    dims: Option<usize>,
    // Removals applied since the last full build.
    churn: usize,
}

impl Stamp {
    fn read(db: &Connection, space: &Space, epoch: i64) -> Result<Self> {
        let (digest, quant, dims, churn) = if has_metadata(db)? {
            db.query_row(
                "SELECT digest,quant,dims,churn FROM ann_snapshots
                WHERE space=? AND epoch=? AND length(digest)=32",
                params![space.key, epoch],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )?
        } else {
            let digest = db.query_row(
                "SELECT digest FROM ann_snapshots
                WHERE space=? AND epoch=? AND length(digest)=32",
                params![space.key, epoch],
                |r| r.get::<_, Vec<u8>>(0),
            )?;
            (digest, None, None, 0)
        };
        let quant = quant.as_deref().map(Quantization::parse).transpose()?;
        let dims = match dims {
            None => None,
            Some(d) => Some(
                usize::try_from(d)
                    .ok()
                    .filter(|d| (1..=MAX_DIMS).contains(d))
                    .ok_or(FAILED)?,
            ),
        };
        if quant.is_some() != dims.is_some() {
            return Err(FAILED.into());
        }
        verify_private_file(&space.path)?;
        let meta = space.path.metadata()?;
        if meta.len() == 0 || meta.len() > MAX_SIZE {
            return Err(FAILED.into());
        }
        Ok(Self {
            epoch,
            digest,
            modified: meta.modified()?,
            len: meta.len(),
            quant,
            dims,
            churn: usize::try_from(churn).map_err(|_| FAILED)?,
        })
    }
}

fn pack(keys: &[i64]) -> Vec<u8> {
    keys.iter().flat_map(|k| k.to_le_bytes()).collect()
}

fn published_keys(db: &Connection, space: &Space) -> Result<Option<Vec<i64>>> {
    if !has_metadata(db)? {
        return Ok(None);
    }
    let Some(Some(blob)) = db
        .query_row(
            "SELECT keys FROM ann_snapshots WHERE space=?",
            [&space.key],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let (chunks, tail) = blob.as_chunks::<8>();
    let keys = chunks
        .iter()
        .map(|c| i64::from_le_bytes(*c))
        .collect::<Vec<_>>();
    let ordered = keys.first().is_none_or(|&k| k > 0) && keys.is_sorted_by(|a, b| a < b);
    if !tail.is_empty() || keys.len() > LIMIT || !ordered {
        return Err(FAILED.into());
    }
    Ok(Some(keys))
}

/// USearch opens paths with narrow C `fopen`. On Windows that uses the active
/// code page, so only ASCII paths round-trip; others fall back to a buffer.
fn native_path(path: &Path) -> Option<&str> {
    path.to_str().filter(|p| !cfg!(windows) || p.is_ascii())
}

fn digest_file(file: &mut File) -> Result<Vec<u8>> {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
    }
    Ok(hasher.finalize().to_vec())
}

/// Stream-verify a private snapshot file's length, mtime and SHA-256 without
/// buffering the entire file in memory.
fn verify_file_digest(path: &Path, stamp: &Stamp) -> Result<fs::Metadata> {
    verify_private_file(path)?;
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if meta.len() != stamp.len || meta.modified()? != stamp.modified {
        return Err(FAILED.into());
    }
    if digest_file(&mut file)? != stamp.digest {
        return Err(FAILED.into());
    }
    Ok(meta)
}

/// Verify SHA-256 via streaming read, then load directly from disk via
/// `Index::load` so peak RAM stays at 1× (no simultaneous Vec + C++ copy) and
/// no OS file handle remains open after returning.
fn restore_verified_file(path: &Path, native: &str, stamp: &Stamp) -> Result<Index> {
    let before = verify_file_digest(path, stamp)?;
    let meta = Index::metadata(native).map_err(|_| FAILED)?;
    let mut index = Index::new(&meta.into()).map_err(|_| FAILED)?;
    index
        .reserve_capacity_and_threads(1, 1)
        .map_err(|_| FAILED)?;
    index.load(native).map_err(|_| FAILED)?;
    simd::attach_cosine_metric(&mut index);
    let after = fs::symlink_metadata(path)?;
    let same_file = after.len() == before.len() && after.modified()? == before.modified()?;
    #[cfg(unix)]
    let same_file = {
        use std::os::unix::fs::MetadataExt;
        same_file && after.dev() == before.dev() && after.ino() == before.ino()
    };
    if !same_file {
        return Err(FAILED.into());
    }
    Ok(index)
}

fn read_verified(path: &Path, stamp: &Stamp) -> Result<Box<[u8]>> {
    verify_private_file(path)?;
    let capacity = usize::try_from(stamp.len).map_err(|_| FAILED)?;
    let mut bytes = Vec::with_capacity(capacity);
    File::open(path)?
        .take(stamp.len + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != stamp.len || Sha256::digest(&bytes).as_slice() != stamp.digest {
        return Err(FAILED.into());
    }
    Ok(bytes.into_boxed_slice())
}

/// A native HNSW index: owned when restored directly from a verified file or
/// built in memory; viewing a verified heap buffer on non-ASCII Windows paths.
/// Once wrapped inside a `Snapshot`, a `Native` is never mutated in place.
enum Native {
    Owned(Index),
    Viewed {
        // Declared first so it drops before the backing buffer it borrows.
        index: Index,
        _backing: Box<[u8]>,
    },
}

impl Native {
    fn index(&self) -> &Index {
        match self {
            Self::Owned(index) | Self::Viewed { index, .. } => index,
        }
    }

    fn view(bytes: Box<[u8]>) -> Result<Self> {
        let meta = Index::metadata_from_buffer(&bytes).map_err(|_| FAILED)?;
        let mut index = Index::new(&meta.into()).map_err(|_| FAILED)?;
        index
            .reserve_capacity_and_threads(1, 1)
            .map_err(|_| FAILED)?;
        // SAFETY: `bytes` is moved into `Self::Viewed` beside `index`, is
        // never mutated, and its boxed heap allocation does not move. Rust
        // drops struct fields in declaration order (`index` before `_backing`).
        unsafe { index.view_from_buffer(&bytes) }.map_err(|_| FAILED)?;
        simd::attach_cosine_metric(&mut index);
        Ok(Self::Viewed {
            index,
            _backing: bytes,
        })
    }
}

fn load_owned_from_buffer(bytes: &[u8]) -> Result<Index> {
    let meta = Index::metadata_from_buffer(bytes).map_err(|_| FAILED)?;
    let mut index = Index::new(&meta.into()).map_err(|_| FAILED)?;
    index
        .reserve_capacity_and_threads(1, 1)
        .map_err(|_| FAILED)?;
    index.load_from_buffer(bytes).map_err(|_| FAILED)?;
    simd::attach_cosine_metric(&mut index);
    Ok(index)
}

fn validate_restored_index(index: &Index, stamp: &Stamp) -> Result<()> {
    let quant = Quantization::from_scalar(index.scalar_kind()).ok_or(FAILED)?;
    let size = index.size();
    if index.metric_kind() != MetricKind::Cos
        || index.multi()
        || !(1..=MAX_DIMS).contains(&index.dimensions())
        || !(1..=LIMIT).contains(&size)
        || stamp.quant.is_some_and(|q| q != quant)
        || stamp.dims.is_some_and(|d| d != index.dimensions())
    {
        return Err(FAILED.into());
    }
    Ok(())
}

/// Restore an independent owned `Index` off-cache for incremental patching so
/// no live cached `Snapshot` is ever mutated in place.
fn open_owned(space: &Space, stamp: &Stamp, expected_keys: &[i64]) -> Result<Index> {
    let index = if let Some(path) = native_path(&space.path) {
        restore_verified_file(&space.path, path, stamp)?
    } else {
        let bytes = read_verified(&space.path, stamp)?;
        load_owned_from_buffer(&bytes)?
    };
    validate_restored_index(&index, stamp)?;
    if index.size() != expected_keys.len()
        || !expected_keys.iter().all(|&k| index.contains(k as u64))
    {
        return Err(FAILED.into());
    }
    Ok(index)
}

pub(super) struct Snapshot {
    // One native search context per partition. Immutable after publication;
    // never performs DB or provider I/O under this lock.
    native: Mutex<Native>,
    stamp: Stamp,
    // Sorted ascending; `None` when a legacy snapshot did not record them.
    keys: Option<Vec<i64>>,
}

impl Snapshot {
    /// Ranked `(seq, cosine similarity)` candidates. SQLite rechecks them.
    pub fn search(&self, vector: &[f32]) -> Result<Vec<(u64, f32)>> {
        let mut query = vector.to_vec();
        normalize_in_place(&mut query)?;
        let native = self.native.lock().map_err(|_| FAILED)?;
        let index = native.index();
        if query.len() != index.dimensions() {
            return Err(SPACE_CHANGED.into());
        }
        let found = index.search(&query, NEIGHBORS).map_err(|_| FAILED)?;
        Ok(found
            .keys
            .into_iter()
            .zip(found.distances)
            .map(|(key, distance)| (key, similarity(distance)))
            .collect())
    }

    /// Restore a published file whose bytes match the recorded digest.
    fn open(space: &Space, stamp: Stamp, keys: Option<Vec<i64>>) -> Result<Self> {
        let native = if let Some(path) = native_path(&space.path) {
            Native::Owned(restore_verified_file(&space.path, path, &stamp)?)
        } else {
            Native::view(read_verified(&space.path, &stamp)?)?
        };
        let index = native.index();
        validate_restored_index(index, &stamp)?;
        let size = index.size();
        // Keys that disagree with the graph only disable incremental reuse.
        let keys = keys.filter(|keys| {
            stamp.quant.is_some()
                && keys.len() == size
                && keys.iter().all(|&k| index.contains(k as u64))
        });
        Ok(Self {
            native: Mutex::new(native),
            stamp,
            keys,
        })
    }
}

fn create(dimensions: usize, quant: Quantization, capacity: usize) -> Result<Index> {
    let options = IndexOptions {
        dimensions,
        metric: MetricKind::Cos,
        quantization: quant.scalar(),
        ..Default::default()
    };
    let mut index = Index::new(&options).map_err(|_| FAILED)?;
    index
        .reserve_capacity_and_threads(capacity.max(1), 1)
        .map_err(|_| FAILED)?;
    simd::attach_cosine_metric(&mut index);
    Ok(index)
}

/// Read `(seq, vector_blob)` rows for `target` (sorted) inside a short SQLite
/// read transaction so C++ USearch HNSW construction never pins a WAL snapshot.
fn fetch_target_rows(db: &Connection, space: &str, target: &[i64]) -> Result<Vec<(i64, Vec<u8>)>> {
    let mut query = db.prepare("SELECT seq,vector FROM ann_embeddings WHERE space=?")?;
    let mut rows = query.query([space])?;
    let mut out = Vec::with_capacity(target.len());
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        if target.binary_search(&seq).is_err() {
            continue;
        }
        out.push((seq, row.get::<_, Vec<u8>>(1)?));
    }
    if out.len() != target.len() {
        return Err(FAILED.into());
    }
    Ok(out)
}

/// Build a fresh HNSW graph in memory from already-fetched `(seq, blob)` rows
/// completely outside any SQLite transaction.
fn build_from_rows(
    rows: &[(i64, Vec<u8>)],
    target_len: usize,
    quant: Quantization,
) -> Result<Index> {
    if rows.len() != target_len || rows.is_empty() {
        return Err(FAILED.into());
    }
    let mut index: Option<Index> = None;
    let mut buf = Vec::new();
    for (seq, blob) in rows {
        decode_normalized_into(blob, &mut buf)?;
        if index.is_none() {
            index = Some(create(buf.len(), quant, target_len)?);
        }
        let native = index.as_ref().ok_or(FAILED)?;
        if buf.len() != native.dimensions() {
            return Err(SPACE_CHANGED.into());
        }
        native.add(*seq as u64, &buf).map_err(|_| FAILED)?;
    }
    index.ok_or_else(|| FAILED.into())
}

/// Read `(seq, vector_blob)` rows for incremental additions inside a short
/// SQLite read transaction.
fn fetch_add_rows(db: &Connection, space: &str, add: &[i64]) -> Result<Vec<(i64, Vec<u8>)>> {
    if add.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = db.prepare(
        "SELECT seq,vector FROM ann_embeddings
        WHERE space=?1 AND seq IN (SELECT value FROM json_each(?2))",
    )?;
    let mut rows = query.query(params![space, serde_json::to_string(add)?])?;
    let mut out = Vec::with_capacity(add.len());
    while let Some(row) = rows.next()? {
        out.push((row.get(0)?, row.get(1)?));
    }
    if out.len() != add.len() {
        return Err(FAILED.into());
    }
    Ok(out)
}

/// Patch an owned off-cache graph completely outside any SQLite transaction
/// and without mutating any live cached `Snapshot`.
fn patch_owned(index: &Index, add_rows: &[(i64, Vec<u8>)], remove: &[i64]) -> Result<()> {
    for &key in remove {
        index.remove(key as u64).map_err(|_| FAILED)?;
    }
    if add_rows.is_empty() {
        return Ok(());
    }
    let needed = index.size() + add_rows.len();
    if needed > index.capacity() {
        let next = needed.max(index.capacity() * 5 / 4).min(LIMIT);
        index
            .reserve_capacity_and_threads(next.max(needed), 1)
            .map_err(|_| FAILED)?;
    }
    let mut buf = Vec::new();
    for (seq, blob) in add_rows {
        decode_normalized_into(blob, &mut buf)?;
        if buf.len() != index.dimensions() {
            return Err(SPACE_CHANGED.into());
        }
        index.add(*seq as u64, &buf).map_err(|_| FAILED)?;
    }
    Ok(())
}

/// Write `index` to a private temporary file and return its digest. Must run
/// inside a ledger write transaction: purge also deletes ANN files under the
/// write lock, so the native writer's file handle never blocks a purge.
fn write_temp(index: &Index, root: &Path) -> Result<(PathBuf, Vec<u8>)> {
    let tmp = root.join(format!("{TEMP_PREFIX}{}{TEMP_SUFFIX}", id()));
    let mut file = create_private_file(&tmp)?;
    let result = (|| -> Result<Vec<u8>> {
        if let Some(path) = native_path(&tmp) {
            // Streams graph pages straight to disk without a heap copy.
            drop(file);
            index.save(path).map_err(|_| FAILED)?;
        } else {
            let len = index.serialized_length();
            if len as u64 > MAX_SIZE {
                return Err(FAILED.into());
            }
            let mut bytes = vec![0; len];
            index.save_to_buffer(&mut bytes).map_err(|_| FAILED)?;
            file.write_all(&bytes)?;
            drop(file);
        }
        verify_private_file(&tmp)?;
        let mut file = OpenOptions::new().read(true).write(true).open(&tmp)?;
        let len = file.metadata()?.len();
        if len == 0 || len > MAX_SIZE {
            return Err(FAILED.into());
        }
        let digest = digest_file(&mut file)?;
        file.sync_all()?;
        Ok(digest)
    })();
    match result {
        Ok(digest) => Ok((tmp, digest)),
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            Err(error)
        }
    }
}

/// Temporary files only exist inside a write transaction, so any left over
/// while we hold the write lock belong to an interrupted writer.
fn sweep_temporaries(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = match entry {
            Ok(e) => e,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name();
        let is_tmp = name
            .to_str()
            .is_some_and(|n| n.starts_with(TEMP_PREFIX) && n.ends_with(TEMP_SUFFIX));
        if !is_tmp {
            continue;
        }
        let is_file = match entry.file_type() {
            Ok(ft) => ft.is_file(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => return Err(err.into()),
        };
        if is_file {
            match fs::remove_file(entry.path()) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
    }
    Ok(())
}

pub(super) struct UnchangedCheck(UnchangedKind);

impl UnchangedCheck {
    pub(super) fn changed() -> Self {
        Self(UnchangedKind::Changed)
    }
}

enum UnchangedKind {
    Changed,
    WarmMatch(usize),
    VerifyCold { stamp: Stamp, count: usize },
}

enum SyncPlan {
    Unchanged {
        stamp: Stamp,
    },
    Empty,
    Patch {
        stamp: Stamp,
        prev_keys: Vec<i64>,
        add_rows: Vec<(i64, Vec<u8>)>,
        remove: Vec<i64>,
        churn: usize,
    },
    Rebuild {
        rows: Vec<(i64, Vec<u8>)>,
    },
}

enum Prepared {
    Unchanged,
    Empty,
    Publish { index: Index, churn: usize },
}

#[derive(Default)]
pub(super) struct Cache(Mutex<HashMap<String, Arc<Snapshot>>>);

impl Cache {
    pub fn get(&self, key: &str) -> Result<Option<Arc<Snapshot>>> {
        Ok(self.0.lock().map_err(|_| FAILED)?.get(key).cloned())
    }

    fn evict(&self, key: &str) {
        if let Ok(mut cache) = self.0.lock() {
            cache.remove(key);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut cache) = self.0.lock() {
            cache.clear();
        }
    }

    /// Check DB-side unchanged conditions using a `cached` snapshot fetched
    /// BEFORE entering `ledger.read` so `Cache.0` is never acquired under a
    /// SQLite reader slot and streaming SHA-256 disk I/O runs after the txn.
    pub fn check_unchanged_db(
        &self,
        db: &Connection,
        space: &Space,
        epoch: i64,
        keys: &[i64],
        quant: Quantization,
        cached: Option<&Snapshot>,
    ) -> Result<UnchangedCheck> {
        let mut sorted = keys.to_vec();
        sorted.sort_unstable();
        if let Some(entry) = cached {
            let dims_ok = cached_dims(db, &space.key)? == entry.stamp.dims;
            let matches = dims_ok
                && entry.stamp.quant == Some(quant)
                && entry.keys.as_deref() == Some(&sorted)
                && Stamp::read(db, space, epoch).is_ok_and(|s| s == entry.stamp);
            return Ok(Self::unchanged_result(if matches {
                UnchangedKind::WarmMatch(sorted.len())
            } else {
                UnchangedKind::Changed
            }));
        }
        if sorted.is_empty() {
            return Ok(UnchangedCheck::changed());
        }
        let Ok(stamp) = Stamp::read(db, space, epoch) else {
            return Ok(UnchangedCheck::changed());
        };
        if stamp.quant != Some(quant) || stamp.dims.is_none() {
            return Ok(UnchangedCheck::changed());
        }
        if cached_dims(db, &space.key)? != stamp.dims {
            return Ok(UnchangedCheck::changed());
        }
        let cached_count: i64 = db.query_row(
            "SELECT count(*) FROM ann_embeddings WHERE space=?",
            [&space.key],
            |r| r.get(0),
        )?;
        if cached_count as usize != sorted.len() {
            return Ok(UnchangedCheck::changed());
        }
        let Ok(Some(published)) = published_keys(db, space) else {
            return Ok(UnchangedCheck::changed());
        };
        if published != sorted {
            return Ok(UnchangedCheck::changed());
        }
        Ok(Self::unchanged_result(UnchangedKind::VerifyCold {
            stamp,
            count: sorted.len(),
        }))
    }

    fn unchanged_result(kind: UnchangedKind) -> UnchangedCheck {
        UnchangedCheck(kind)
    }

    /// Complete an unchanged check outside any SQLite transaction.
    pub fn finish_unchanged(&self, space: &Space, check: UnchangedCheck) -> Option<usize> {
        match check.0 {
            UnchangedKind::Changed => None,
            UnchangedKind::WarmMatch(count) => Some(count),
            UnchangedKind::VerifyCold { stamp, count } => verify_file_digest(&space.path, &stamp)
                .is_ok()
                .then_some(count),
        }
    }

    pub fn load(&self, ledger: &Ledger, space: &Space) -> Result<Arc<Snapshot>> {
        // Retry briefly across the narrow window where a concurrent `sync`
        // replaces `space.path` on disk just before its SQLite WAL transaction
        // commits the matching `ann_snapshots` row.
        for attempt in 0..5 {
            // Metadata and keys come from one short snapshot; `Cache.0` is never
            // held across SQLite reads or disk I/O.
            let current = ledger.read(|db| {
                Ok((
                    Stamp::read(db, space, purge_epoch(db)?)?,
                    published_keys(db, space).unwrap_or(None),
                ))
            });
            let (stamp, keys) = match current {
                Ok(v) => v,
                Err(err) => {
                    self.evict(&space.key);
                    return Err(err);
                }
            };
            {
                let cache = self.0.lock().map_err(|_| FAILED)?;
                if let Some(entry) = cache.get(&space.key)
                    && entry.stamp == stamp
                {
                    return Ok(entry.clone());
                }
            }
            match Snapshot::open(space, stamp.clone(), keys) {
                Ok(opened) => {
                    let snapshot = Arc::new(opened);
                    let mut cache = self.0.lock().map_err(|_| FAILED)?;
                    cache.insert(space.key.clone(), snapshot.clone());
                    return Ok(snapshot);
                }
                Err(err) => {
                    if attempt + 1 >= 5 {
                        return Err(err);
                    }
                    let moved = ledger
                        .read(|db| Stamp::read(db, space, purge_epoch(db)?))
                        .is_ok_and(|latest| latest != stamp);
                    if !moved {
                        std::thread::sleep(std::time::Duration::from_millis(5 * (attempt + 1)));
                    }
                }
            }
        }
        Err(FAILED.into())
    }

    /// Bring the published index in line with the partition's cached
    /// embeddings. All HNSW graph builds and incremental patches execute
    /// completely outside SQLite transactions and off-cache; the live cached
    /// `Arc<Snapshot>` is only replaced atomically after `ledger.write` commits.
    pub fn sync(
        &self,
        ledger: &Ledger,
        space: &Space,
        epoch: i64,
        quant: Quantization,
    ) -> Result<usize> {
        let cached_stamp = self.get(&space.key)?.map(|s| s.stamp.clone());
        let (target, obsolete, plan) = ledger.read(|db| {
            check_epoch(db, epoch)?;
            let (mut target, mut missing) = space.eligible(db)?;
            missing.sort_unstable();
            target.retain(|key| missing.binary_search(key).is_err());
            target.sort_unstable();
            // Discard only cached rows seen by this snapshot. A second
            // process may be adding pages while the graph is serialized.
            let mut obsolete = db
                .prepare("SELECT seq FROM ann_embeddings WHERE space=?")?
                .query_map([&space.key], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            obsolete.retain(|seq| target.binary_search(seq).is_err());
            if target.is_empty() {
                return Ok((target, obsolete, SyncPlan::Empty));
            }
            let db_dims = cached_dims(db, &space.key)?;
            if let Ok(stamp) = Stamp::read(db, space, epoch)
                && stamp.quant == Some(quant)
                && stamp.dims.is_some()
                && stamp.dims == db_dims
                && let Ok(Some(prev_keys)) = published_keys(db, space)
            {
                let add = sorted_difference(&target, &prev_keys);
                let remove = sorted_difference(&prev_keys, &target);
                let churn = stamp.churn + remove.len();
                if add.is_empty() && remove.is_empty() {
                    return Ok((target, obsolete, SyncPlan::Unchanged { stamp }));
                }
                // Removed slots are recycled by later adds, but the graph
                // degrades with heavy turnover; rebuild after enough churn.
                if churn * 4 <= target.len() && add.len() <= target.len() / 2 + 64 {
                    let add_rows = fetch_add_rows(db, &space.key, &add)?;
                    return Ok((
                        target,
                        obsolete,
                        SyncPlan::Patch {
                            stamp,
                            prev_keys,
                            add_rows,
                            remove,
                            churn,
                        },
                    ));
                }
            }
            let rows = fetch_target_rows(db, &space.key, &target)?;
            Ok((target, obsolete, SyncPlan::Rebuild { rows }))
        })?;

        let prepared = match plan {
            SyncPlan::Unchanged { stamp } => {
                let verified = cached_stamp.as_ref() == Some(&stamp)
                    || verify_file_digest(&space.path, &stamp).is_ok();
                if verified {
                    if obsolete.is_empty() {
                        return Ok(target.len());
                    }
                    Prepared::Unchanged
                } else {
                    let rows = ledger.read(|db| {
                        check_epoch(db, epoch)?;
                        fetch_target_rows(db, &space.key, &target)
                    })?;
                    let index = build_from_rows(&rows, target.len(), quant)?;
                    Prepared::Publish { index, churn: 0 }
                }
            }
            SyncPlan::Empty => Prepared::Empty,
            SyncPlan::Patch {
                stamp,
                prev_keys,
                add_rows,
                remove,
                churn,
            } => {
                let patched = open_owned(space, &stamp, &prev_keys).and_then(|index| {
                    patch_owned(&index, &add_rows, &remove)?;
                    if index.size() == target.len() {
                        Ok(index)
                    } else {
                        Err(FAILED.into())
                    }
                });
                match patched {
                    Ok(index) => Prepared::Publish { index, churn },
                    Err(err) if err.0 == SPACE_CHANGED => return Err(err),
                    // Self-heal any unexpected on-disk/patch error with a clean off-txn rebuild.
                    Err(_) => {
                        let rows = ledger.read(|db| {
                            check_epoch(db, epoch)?;
                            fetch_target_rows(db, &space.key, &target)
                        })?;
                        let index = build_from_rows(&rows, target.len(), quant)?;
                        Prepared::Publish { index, churn: 0 }
                    }
                }
            }
            SyncPlan::Rebuild { rows } => {
                let index = build_from_rows(&rows, target.len(), quant)?;
                Prepared::Publish { index, churn: 0 }
            }
        };

        let empty = matches!(prepared, Prepared::Empty);
        let published = ledger.write(|db| {
            check_epoch(db, epoch)?;
            ensure_schema(db)?;
            if !obsolete.is_empty() {
                db.execute(
                    "DELETE FROM ann_embeddings WHERE space=? AND seq IN (SELECT value FROM json_each(?))",
                    params![space.key, serde_json::to_string(&obsolete)?],
                )?;
            }
            match prepared {
                Prepared::Unchanged => Ok(None),
                Prepared::Empty => {
                    db.execute("DELETE FROM ann_snapshots WHERE space=?", [&space.key])?;
                    if space.path.try_exists()? {
                        verify_private_file(&space.path)?;
                        match fs::remove_file(&space.path) {
                            Ok(()) => {}
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                            Err(err) => return Err(err.into()),
                        }
                    }
                    Ok(None)
                }
                Prepared::Publish { index, churn } => {
                    let stamp = publish_file(db, space, epoch, &index, &target, churn)?;
                    Ok(Some((index, stamp)))
                }
            }
        })?;
        let count = target.len();
        if empty {
            self.evict(&space.key);
        }
        if let Some((index, stamp)) = published {
            let snapshot = Arc::new(Snapshot {
                native: Mutex::new(Native::Owned(index)),
                stamp,
                keys: Some(target),
            });
            self.0
                .lock()
                .map_err(|_| FAILED)?
                .insert(space.key.clone(), snapshot);
        }
        Ok(count)
    }
}

fn replace_file(tmp: &Path, dest: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        for attempt in 0..8 {
            match fs::rename(tmp, dest) {
                Ok(()) => return Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied && attempt < 7 => {
                    std::thread::sleep(std::time::Duration::from_millis(5 * (attempt + 1)));
                }
                Err(err) => return Err(err.into()),
            }
        }
    }
    fs::rename(tmp, dest)?;
    Ok(())
}

/// Atomically replace the published file and its metadata row. Runs inside
/// the write transaction that also re-checked the purge epoch.
fn publish_file(
    db: &Connection,
    space: &Space,
    epoch: i64,
    index: &Index,
    keys: &[i64],
    churn: usize,
) -> Result<Stamp> {
    let root = space.path.parent().ok_or(FAILED)?;
    sweep_temporaries(root)?;
    let quant = Quantization::from_scalar(index.scalar_kind()).ok_or(FAILED)?;
    let (tmp, digest) = write_temp(index, root)?;
    let renamed = (|| -> Result<()> {
        if space.path.try_exists()? {
            verify_private_file(&space.path)?;
        }
        replace_file(&tmp, &space.path)?;
        #[cfg(unix)]
        File::open(root)?.sync_all()?;
        Ok(())
    })();
    if let Err(error) = renamed {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    db.execute(
        "INSERT OR REPLACE INTO ann_snapshots(space,epoch,digest,quant,dims,keys,churn)
        VALUES(?,?,?,?,?,?,?)",
        params![
            space.key,
            epoch,
            digest,
            quant.name(),
            index.dimensions() as i64,
            pack(keys),
            churn as i64
        ],
    )?;
    Stamp::read(db, space, epoch)
}

fn sorted_difference(left: &[i64], right: &[i64]) -> Vec<i64> {
    left.iter()
        .copied()
        .filter(|k| right.binary_search(k).is_err())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized(vector: &[f32]) -> Result<Vec<f32>> {
        let mut out = vector.to_vec();
        normalize_in_place(&mut out)?;
        Ok(out)
    }

    fn synthetic(count: usize, dims: usize, seed: u64) -> Vec<Vec<f32>> {
        let mut state = seed | 1;
        (0..count)
            .map(|_| {
                (0..dims)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        (state >> 11) as f32 / (1u64 << 53) as f32 * 2.0 - 1.0
                    })
                    .collect()
            })
            .collect()
    }

    fn exact(vectors: &[Vec<f32>], query: &[f32], k: usize) -> Vec<u64> {
        let query = normalized(query).unwrap();
        let mut scored = vectors
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let v = normalized(v).unwrap();
                (
                    i as u64 + 1,
                    v.iter().zip(&query).map(|(a, b)| a * b).sum::<f32>(),
                )
            })
            .collect::<Vec<_>>();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.into_iter().take(k).map(|s| s.0).collect()
    }

    fn clustered(centers: &[Vec<f32>], per_cluster: usize, scale: f32, seed: u64) -> Vec<Vec<f32>> {
        let dims = centers[0].len();
        let noise = synthetic(centers.len() * per_cluster, dims, seed);
        let mut out = Vec::with_capacity(centers.len() * per_cluster);
        for (c, center) in centers.iter().enumerate() {
            for i in 0..per_cluster {
                out.push(
                    center
                        .iter()
                        .zip(&noise[c * per_cluster + i])
                        .map(|(&a, &b)| a + scale * b)
                        .collect(),
                );
            }
        }
        out
    }

    fn search_hits(
        vectors: &[Vec<f32>],
        queries: &[Vec<f32>],
        quant: Quantization,
        k: usize,
    ) -> Vec<Vec<u64>> {
        let dims = vectors[0].len();
        let index = create(dims, quant, vectors.len()).unwrap();
        for (i, v) in vectors.iter().enumerate() {
            index.add(i as u64 + 1, &normalized(v).unwrap()).unwrap();
        }
        queries
            .iter()
            .map(|q| index.search(&normalized(q).unwrap(), k).unwrap().keys)
            .collect()
    }

    #[test]
    fn quantized_graphs_agree_with_exact_top_k() {
        let (dims, k) = (128, 10);
        let centers = synthetic(40, dims, 7);
        let vectors = clustered(&centers, 40, 0.35, 0x55aa);
        let queries = clustered(&centers, 2, 0.25, 0x9933);
        let truth = queries
            .iter()
            .map(|q| exact(&vectors, q, k))
            .collect::<Vec<_>>();
        let f32_hits = search_hits(&vectors, &queries, Quantization::F32, k);
        let f16_hits = search_hits(&vectors, &queries, Quantization::F16, k);
        let i8_hits = search_hits(&vectors, &queries, Quantization::I8, k);

        let overlap = |a: &[Vec<u64>], b: &[Vec<u64>]| -> f64 {
            let hits: usize = a
                .iter()
                .zip(b)
                .map(|(lhs, rhs)| lhs.iter().filter(|key| rhs.contains(key)).count())
                .sum();
            hits as f64 / (a.len() * k) as f64
        };

        let f32_recall = overlap(&f32_hits, &truth);
        let f16_recall = overlap(&f16_hits, &truth);
        let i8_recall = overlap(&i8_hits, &truth);
        let f16_vs_f32 = overlap(&f16_hits, &f32_hits);
        assert!(f32_recall >= 0.95, "f32 recall {f32_recall}");
        assert!(f16_recall >= 0.95, "f16 recall {f16_recall}");
        assert!(f16_vs_f32 >= 0.95, "f16 vs f32 agreement {f16_vs_f32}");
        assert!(i8_recall >= 0.85, "i8 recall {i8_recall}");
    }

    #[test]
    fn similarity_is_cosine_and_clamped() {
        assert_eq!(similarity(0.0), 1.0);
        assert_eq!(similarity(1.0), 0.0);
        assert_eq!(similarity(2.0), -1.0);
        assert_eq!(similarity(-0.5), 1.0);
        assert_eq!(similarity(3.0), -1.0);
        assert_eq!(similarity(f32::NAN), -1.0);
        for quant in [Quantization::F32, Quantization::F16, Quantization::I8] {
            let index = create(3, quant, 4).unwrap();
            for (key, v) in [
                (1, [1., 0., 0.]),
                (2, [0.6, 0.8, 0.]),
                (3, [0., 1., 0.]),
                (4, [-1., 0., 0.]),
            ] {
                index.add(key, &normalized(&v).unwrap()).unwrap();
            }
            let found = index.search(&[1f32, 0., 0.], 4).unwrap();
            assert_eq!(found.keys, vec![1, 2, 3, 4], "{quant:?}");
            let scores = found
                .distances
                .iter()
                .map(|&d| similarity(d))
                .collect::<Vec<_>>();
            for (got, want) in scores.iter().zip([1., 0.6, 0., -1.]) {
                assert!((got - want).abs() < 0.02, "{quant:?}: {scores:?}");
            }
        }
    }

    #[test]
    fn quantization_parsing_and_defaults() {
        assert_eq!(Quantization::default(), Quantization::F16);
        for q in [Quantization::F32, Quantization::F16, Quantization::I8] {
            assert_eq!(Quantization::parse(q.name()).unwrap(), q);
            assert_eq!(Quantization::parse(&q.name().to_uppercase()).unwrap(), q);
            assert_eq!(Quantization::from_scalar(q.scalar()), Some(q));
        }
        for bad in ["", "bf16", "f64", " f16", "f16 "] {
            assert!(Quantization::parse(bad).is_err(), "accepted {bad:?}");
        }
    }

    fn table(rows: &[(i64, Vec<f32>)]) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE ann_embeddings(space TEXT NOT NULL, seq INTEGER NOT NULL,
            vector BLOB NOT NULL, PRIMARY KEY(space,seq));",
        )
        .unwrap();
        for (seq, vector) in rows {
            let bytes = vector
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>();
            db.execute(
                "INSERT INTO ann_embeddings VALUES('s',?,?)",
                params![seq, bytes],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO ann_embeddings VALUES('other',1,?)",
            [vec![0u8; 8]],
        )
        .unwrap();
        db
    }

    #[test]
    fn batched_build_uses_only_target_rows_and_rejects_mixed_dimensions() {
        let rows = (1..=100)
            .map(|seq| (seq, synthetic(1, 8, seq as u64)[0].clone()))
            .collect::<Vec<_>>();
        let db = table(&rows);
        let plan: String = db
            .query_row(
                "EXPLAIN QUERY PLAN SELECT seq,vector FROM ann_embeddings WHERE space=?",
                ["s"],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan.contains("SEARCH ann_embeddings USING INDEX"),
            "unexpected plan: {plan}"
        );
        let target = (1..=100).filter(|s| s % 3 != 0).collect::<Vec<i64>>();
        let fetched = fetch_target_rows(&db, "s", &target).unwrap();
        let index = build_from_rows(&fetched, target.len(), Quantization::F16).unwrap();
        assert_eq!(index.size(), target.len());
        assert_eq!(index.scalar_kind(), ScalarKind::F16);
        assert!(target.iter().all(|&k| index.contains(k as u64)));
        assert!(!index.contains(3));
        // A target key without a cached row means the snapshot moved.
        assert!(fetch_target_rows(&db, "s", &[1, 2, 199]).is_err());
        db.execute(
            "UPDATE ann_embeddings SET vector=X'0000803F0000803F' WHERE seq=2 AND space='s'",
            [],
        )
        .unwrap();
        let mixed = fetch_target_rows(&db, "s", &[1, 2]).unwrap();
        assert_eq!(
            build_from_rows(&mixed, 2, Quantization::F32)
                .err()
                .unwrap()
                .0,
            SPACE_CHANGED
        );
    }

    #[test]
    fn patch_adds_and_removes_on_owned_copy_leaving_original_view_untouched() {
        let rows = (1..=40)
            .map(|seq| (seq, synthetic(1, 8, seq as u64 + 1000)[0].clone()))
            .collect::<Vec<_>>();
        let db = table(&rows);
        let first = (1..=30).collect::<Vec<i64>>();
        let fetched = fetch_target_rows(&db, "s", &first).unwrap();
        let index = build_from_rows(&fetched, first.len(), Quantization::F16).unwrap();
        let mut bytes = vec![0; index.serialized_length()];
        index.save_to_buffer(&mut bytes).unwrap();
        drop(index);
        let viewed = Native::view(bytes.clone().into_boxed_slice()).unwrap();
        let owned = load_owned_from_buffer(&bytes).unwrap();
        let probe = normalized(&rows[34].1).unwrap();
        assert_ne!(viewed.index().search(&probe, 1).unwrap().keys, vec![35]);
        let add_rows = fetch_add_rows(&db, "s", &[35, 36]).unwrap();
        patch_owned(&owned, &add_rows, &[1, 2, 3]).unwrap();
        // Original viewed snapshot stays completely untouched while the owned copy is patched.
        assert_eq!(viewed.index().size(), 30);
        assert!(viewed.index().contains(1));
        assert_eq!(owned.size(), 29);
        assert!(!owned.contains(1));
        let found = owned.search(&probe, 1).unwrap();
        assert_eq!(found.keys, vec![35]);
        assert!(similarity(found.distances[0]) > 0.99);
        // Remove-only patch skips SQLite add query cleanly.
        patch_owned(&owned, &[], &[4, 5]).unwrap();
        assert_eq!(owned.size(), 27);
        assert!(!owned.contains(4));
        assert!(fetch_add_rows(&db, "s", &[99]).is_err());
    }

    #[test]
    fn legacy_ann_snapshots_table_upgrades_in_place() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE memories(seq INTEGER PRIMARY KEY);
            CREATE TABLE ann_embeddings(
                space TEXT NOT NULL, seq INTEGER NOT NULL REFERENCES memories(seq) ON DELETE CASCADE,
                vector BLOB NOT NULL, PRIMARY KEY(space,seq));
            CREATE TABLE ann_snapshots(
                space TEXT PRIMARY KEY, epoch INTEGER NOT NULL, digest BLOB NOT NULL);
            INSERT INTO ann_snapshots VALUES('legacy', 0, zeroblob(32));",
        )
        .unwrap();
        assert!(!has_schema(&db).unwrap());
        ensure_schema(&db).unwrap();
        assert!(has_schema(&db).unwrap());
        let (quant, dims, churn): (Option<String>, Option<i64>, i64) = db
            .query_row(
                "SELECT quant,dims,churn FROM ann_snapshots WHERE space='legacy'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((quant, dims, churn), (None, None, 0));
    }

    #[test]
    fn interrupted_temporaries_are_swept_but_published_files_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir
            .path()
            .join(format!("{TEMP_PREFIX}leftover{TEMP_SUFFIX}"));
        let kept = dir.path().join(format!("ann-{}.usearch", "0".repeat(64)));
        fs::write(&tmp, b"x").unwrap();
        fs::write(&kept, b"x").unwrap();
        sweep_temporaries(dir.path()).unwrap();
        assert!(!tmp.exists());
        assert!(kept.exists());
    }
}
