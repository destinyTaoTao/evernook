//! Keep SQLite embeddings authoritative. Only restore bytes we published,
//! after checking the local file's permissions, size, purge epoch and digest.
use super::{LIMIT, Space, check_epoch, purge_epoch};
use crate::embeddings::{MAX_DIMS, decode};
use evernook_storage::{Ledger, Result, verify_private_file, write_private};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    sync::{Arc, Mutex},
    time::SystemTime,
};
use usearch::{Index, IndexOptions, MetricKind, ScalarKind};

const FAILED: &str = "ann_unavailable";
const MAX_SIZE: u64 = (LIMIT * (MAX_DIMS * 4 + 1024) + 65536) as u64;

#[derive(Eq, PartialEq)]
struct Stamp {
    epoch: i64,
    digest: Vec<u8>,
    modified: SystemTime,
    len: u64,
}
impl Stamp {
    fn read(db: &Connection, space: &Space, epoch: i64) -> Result<Self> {
        let digest = db.query_row(
            "SELECT digest FROM ann_snapshots WHERE space=? AND epoch=? AND length(digest)=32",
            params![space.key, epoch],
            |r| r.get(0),
        )?;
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
        })
    }
}

pub(super) struct Snapshot {
    // One native search context per partition. No provider I/O under this lock.
    index: Mutex<Index>,
    stamp: Stamp,
    keys: Option<Vec<i64>>,
}
impl Snapshot {
    pub fn search(&self, vector: &[f32]) -> Result<Vec<u64>> {
        let index = self.index.lock().map_err(|_| FAILED)?;
        if vector.len() != index.dimensions() {
            return Err("embedding_space_changed".into());
        }
        Ok(index.search(vector, 12).map_err(|_| FAILED)?.keys)
    }
}

#[derive(Default)]
pub(super) struct Cache(Mutex<HashMap<String, Arc<Snapshot>>>);

impl Cache {
    pub fn unchanged(
        &self,
        db: &Connection,
        space: &Space,
        epoch: i64,
        keys: &[i64],
    ) -> Result<bool> {
        let cache = self.0.lock().map_err(|_| FAILED)?;
        let Some(entry) = cache.get(&space.key) else {
            return Ok(false);
        };
        Ok(entry.keys.as_deref() == Some(keys)
            && Stamp::read(db, space, epoch).is_ok_and(|s| s == entry.stamp))
    }

    pub fn load(&self, ledger: &Ledger, space: &Space) -> Result<Arc<Snapshot>> {
        let stamp = ledger.read(|db| Stamp::read(db, space, purge_epoch(db)?));
        let mut cache = self.0.lock().map_err(|_| FAILED)?;
        let stamp = stamp.inspect_err(|_| {
            cache.remove(&space.key);
        })?;
        if let Some(entry) = cache.get(&space.key)
            && entry.stamp == stamp
        {
            return Ok(entry.clone());
        }
        cache.remove(&space.key);
        let mut bytes = Vec::new();
        fs::File::open(&space.path)?
            .take(stamp.len + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != stamp.len || Sha256::digest(&bytes).as_slice() != stamp.digest {
            return Err(FAILED.into());
        }
        let index = Index::restore_from_buffer(&bytes).map_err(|_| FAILED)?;
        if !(1..=MAX_DIMS).contains(&index.dimensions()) || !(1..=LIMIT).contains(&index.size()) {
            return Err(FAILED.into());
        }
        let snapshot = Arc::new(Snapshot {
            index: Mutex::new(index),
            stamp,
            keys: None,
        });
        cache.insert(space.key.clone(), snapshot.clone());
        Ok(snapshot)
    }

    pub fn publish(&self, ledger: &Ledger, space: &Space, epoch: i64) -> Result<usize> {
        // Stream cached blobs into the index rather than retaining the entire
        // input matrix. The slow graph build never acquires a write lock.
        let (keys, index, obsolete) = ledger.read(|db| {
            check_epoch(db, epoch)?;
            let (keys, index) = build(db, space)?;
            // Discard only cached rows seen by this snapshot. A second
            // process may be adding pages while the graph is serialized.
            let obsolete = db
                .prepare("SELECT seq FROM ann_embeddings WHERE space=? AND seq NOT IN (SELECT value FROM json_each(?))")?
                .query_map(params![space.key, serde_json::to_string(&keys)?], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            Ok((keys, index, obsolete))
        })?;
        let mut bytes = Vec::new();
        if let Some(index) = &index {
            let len = index.serialized_length();
            if len as u64 > MAX_SIZE {
                return Err(FAILED.into());
            }
            bytes.resize(len, 0);
            index.save_to_buffer(&mut bytes).map_err(|_| FAILED)?;
        }
        let digest = Sha256::digest(&bytes);
        let count = keys.len();
        let published = ledger.write(|db| {
            check_epoch(db, epoch)?;
            if !obsolete.is_empty() {
                db.execute(
                    "DELETE FROM ann_embeddings WHERE space=? AND seq IN (SELECT value FROM json_each(?))",
                    params![space.key, serde_json::to_string(&obsolete)?],
                )?;
            }
            let Some(index) = index else {
                db.execute("DELETE FROM ann_snapshots WHERE space=?", [&space.key])?;
                if space.path.try_exists()? {
                    verify_private_file(&space.path)?;
                    fs::remove_file(&space.path)?;
                }
                return Ok(None);
            };
            write_private(&space.path, &bytes)?;
            db.execute("INSERT OR REPLACE INTO ann_snapshots(space,epoch,digest) VALUES(?,?,?)", params![space.key, epoch, digest.as_slice()])?;
            let stamp = Stamp::read(db, space, epoch)?;
            Ok(Some(Snapshot {
                index: Mutex::new(index),
                stamp,
                keys: Some(keys),
            }))
        })?;
        let mut cache = self.0.lock().map_err(|_| FAILED)?;
        cache.remove(&space.key);
        if let Some(snapshot) = published {
            cache.insert(space.key.clone(), Arc::new(snapshot));
        }
        Ok(count)
    }
}

fn build(db: &Connection, space: &Space) -> Result<(Vec<i64>, Option<Index>)> {
    let (mut keys, missing) = space.eligible(db)?;
    let missing = missing
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    keys.retain(|key| !missing.contains(key));
    let mut index: Option<Index> = None;
    let mut query = db.prepare("SELECT vector FROM ann_embeddings WHERE space=? AND seq=?")?;
    for key in &keys {
        let blob: Vec<u8> = query.query_row(params![space.key, key], |r| r.get(0))?;
        let vector = decode(&blob)?;
        if index.is_none() {
            let options = IndexOptions {
                dimensions: vector.len(),
                metric: MetricKind::Cos,
                quantization: ScalarKind::F32,
                ..Default::default()
            };
            let native = Index::new(&options).map_err(|_| FAILED)?;
            native
                .reserve_capacity_and_threads(keys.len(), 1)
                .map_err(|_| FAILED)?;
            index = Some(native);
        }
        let native = index.as_ref().unwrap();
        if vector.len() != native.dimensions() {
            return Err("embedding_space_changed".into());
        }
        native.add(*key as u64, &vector).map_err(|_| FAILED)?;
    }
    Ok((keys, index))
}
