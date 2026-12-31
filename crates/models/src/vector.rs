//! The ANN contributes candidate IDs and similarity scores only.
//! Authorization, budgets, exclusions and visibility are rechecked by the
//! ledger before returning any memory.
mod index;
mod simd;

use index::Quantization;

use crate::{
    Models,
    embeddings::BATCH,
    providers::{Provider, Router},
};
use evernook_memory::{fact_at, projection, validate_context};
use evernook_storage::{Ledger, Result, authorize, credential_signal, now, timestamp};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

const LOG: &str = "CREATE TABLE IF NOT EXISTS ann_embeddings(
    space TEXT NOT NULL, seq INTEGER NOT NULL REFERENCES memories(seq) ON DELETE CASCADE,
    vector BLOB NOT NULL, PRIMARY KEY(space,seq));
    CREATE TABLE IF NOT EXISTS ann_snapshots(
    space TEXT PRIMARY KEY, epoch INTEGER NOT NULL, digest BLOB NOT NULL,
    quant TEXT, dims INTEGER, keys BLOB, churn INTEGER NOT NULL DEFAULT 0);";
const KINDS: &str = "('episode','fact','experience','insight')";
const LIMIT: usize = 10_000;

#[derive(Default)]
pub(crate) struct Vectors {
    last: Mutex<Option<Instant>>,
    building: Mutex<()>,
    cache: index::Cache,
    quantization: Mutex<Quantization>,
}

struct Space<'a> {
    key: String,
    path: PathBuf,
    privacy: i64,
    provider: &'a Provider,
}

impl<'a> Space<'a> {
    fn new(ledger: &Ledger, provider: &'a Provider, privacy: i64) -> Self {
        let identity = json!([
            provider.base_url,
            provider.model,
            provider.remote,
            ledger.identity,
            privacy
        ]);
        let key = format!("ann-{:x}", Sha256::digest(identity.to_string().as_bytes()));
        let path = ledger.root.join(format!("{key}.usearch"));
        Self {
            key,
            path,
            privacy,
            provider,
        }
    }

    fn eligible(&self, db: &Connection) -> Result<(Vec<i64>, Vec<i64>)> {
        let sql = format!(
            "{} SELECT v.seq,e.seq IS NULL FROM visible v
            LEFT JOIN ann_embeddings e ON e.space=?4 AND e.seq=v.seq
            WHERE v.privacy=?1 AND v.kind IN {KINDS} ORDER BY v.seq DESC LIMIT {LIMIT}",
            projection(db)?
        );
        let mut query = db.prepare(&sql)?;
        let mut rows = query.query(params![self.privacy, now(), None::<&str>, self.key])?;
        let (mut keys, mut missing) = (Vec::new(), Vec::new());
        while let Some(row) = rows.next()? {
            let key = row.get(0)?;
            keys.push(key);
            if row.get::<_, bool>(1)? {
                missing.push(key);
            }
        }
        Ok((keys, missing))
    }

    // Recheck the page in a fresh snapshot immediately before dispatch.
    fn page(&self, db: &Connection, keys: &[i64]) -> Result<Vec<(i64, String)>> {
        let sql = format!(
            "{} SELECT seq,body FROM visible
            WHERE seq IN (SELECT value FROM json_each(?4)) AND privacy=?1 AND kind IN {KINDS}
            ORDER BY seq DESC",
            projection(db)?
        );
        Ok(db
            .prepare(&sql)?
            .query_map(
                params![self.privacy, now(), None::<&str>, json!(keys).to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn add_page(&self, ledger: &Ledger, router: &Router, epoch: i64, keys: &[i64]) -> Result<()> {
        let page = ledger.read(|db| {
            check_epoch(db, epoch)?;
            self.page(db, keys)
        })?;
        if page.is_empty() {
            return Ok(());
        }
        let inputs = page
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>();
        let verify = || {
            ledger
                .read(|db| {
                    check_epoch(db, epoch)?;
                    Ok(self.page(db, keys)? == page)
                })
                .unwrap_or(false)
        };
        let vectors = router.embed(self.provider, &inputs, false, &verify)?;
        ledger.write(|db| {
            check_epoch(db, epoch)?;
            let visible = self.page(db, keys)?;
            // A temporary provider change must not poison the cache. The next
            // retry can complete the missing page using the original model.
            let bytes_per_row = vectors[0].len() as i64 * 4;
            if db.query_row(
                "SELECT EXISTS(SELECT 1 FROM ann_embeddings WHERE space=? AND length(vector)<>?)",
                params![self.key, bytes_per_row],
                |r| r.get::<_, bool>(0),
            )? {
                return Err("embedding_space_changed".into());
            }
            let mut insert =
                db.prepare("INSERT OR IGNORE INTO ann_embeddings(space,seq,vector) VALUES(?,?,?)")?;
            for (row, vector) in page.iter().zip(vectors) {
                if visible.contains(row) {
                    let bytes = vector
                        .iter()
                        .flat_map(|v| v.to_le_bytes())
                        .collect::<Vec<_>>();
                    insert.execute(params![self.key, row.0, bytes])?;
                }
            }
            Ok(())
        })
    }
}

fn purge_epoch(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(rowid),0) FROM controls WHERE kind='purge'",
        [],
        |r| r.get(0),
    )?)
}

fn check_epoch(db: &Connection, expected: i64) -> Result<()> {
    if purge_epoch(db)? != expected {
        return Err("ann_rebuild_interrupted_by_purge".into());
    }
    Ok(())
}

impl Vectors {
    pub fn new(ledger: &Ledger, router: &Router) -> Result<Self> {
        if router.selected("embedding", 0, false).is_some() {
            ledger.write(index::ensure_schema)?;
        }
        Ok(Self::default())
    }

    fn quantization(&self) -> Result<Quantization> {
        Ok(*self.quantization.lock().map_err(|_| "ann_unavailable")?)
    }

    fn rebuild(
        &self,
        ledger: &Ledger,
        router: &Router,
        privacy: i64,
        max_new: usize,
    ) -> Result<usize> {
        let provider = router
            .selected("embedding", privacy, false)
            .ok_or("embedding_unconfigured")?;
        let _guard = self
            .building
            .try_lock()
            .map_err(|_| "ann_rebuild_in_progress")?;
        let space = Space::new(ledger, provider, privacy);
        let quant = self.quantization()?;
        if !ledger.read(index::has_schema)? {
            ledger.write(index::ensure_schema)?;
        }
        let cached_entry = self.cache.get(&space.key)?;
        let (epoch, unchanged_check, mut missing) = ledger.read(|db| {
            let (keys, missing) = space.eligible(db)?;
            let epoch = purge_epoch(db)?;
            let check = if missing.is_empty() {
                self.cache.check_unchanged_db(
                    db,
                    &space,
                    epoch,
                    &keys,
                    quant,
                    cached_entry.as_deref(),
                )?
            } else {
                index::UnchangedCheck::changed()
            };
            Ok((epoch, check, missing))
        })?;
        if let Some(count) = self.cache.finish_unchanged(&space, unchanged_check) {
            return Ok(count);
        }
        missing.truncate(max_new);
        for batch in missing.chunks(BATCH) {
            space.add_page(ledger, router, epoch, batch)?;
        }
        self.cache.sync(ledger, &space, epoch, quant)
    }
}

impl Models {
    pub(crate) fn rebuild(&self, args: &Value) -> Result<Value> {
        if args.as_object().is_none_or(|a| {
            a.keys()
                .any(|k| !matches!(k.as_str(), "private" | "quantization"))
        }) {
            return Err("invalid_arguments".into());
        }
        let private = args
            .get("private")
            .map_or(Some(false), Value::as_bool)
            .ok_or("invalid_arguments")?;
        if let Some(val) = args.get("quantization") {
            let name = val.as_str().ok_or("invalid_arguments")?;
            self.set_vector_quantization(name)?;
        }
        let router = self.state()?.router.clone();
        let count = self
            .vectors
            .rebuild(&self.ledger, &router, i64::from(private), LIMIT)?;
        Ok(json!({"indexed":count}))
    }

    pub(crate) fn tick_vectors(&self) -> Result<()> {
        let router = self.state()?.router.clone();
        if router.selected("embedding", 0, false).is_none() {
            return Ok(());
        }
        {
            let mut last = self.vectors.last.lock().map_err(|_| "ann_unavailable")?;
            if last.is_some_and(|at| at.elapsed() < Duration::from_secs(30)) {
                return Ok(());
            }
            *last = Some(Instant::now());
        }
        let mut result = Ok(());
        for privacy in [0, 1] {
            if router.selected("embedding", privacy, false).is_some() {
                result = result.and(
                    self.vectors
                        .rebuild(&self.ledger, &router, privacy, 32)
                        .map(|_| ()),
                );
            }
        }
        result
    }

    /// A lexical lookup authorizes and reads in one snapshot. Only a possible
    /// outbound embedding or rerank request needs a separate preflight
    /// authorization.
    pub fn context(&self, token: &str, args: &Value) -> Result<Value> {
        let router = self.state()?.router.clone();
        let enabled = router
            .selected("embedding", 0, args["remote_embedding"] != true)
            .is_some();
        let hits = if enabled {
            self.vector_hits(token, args)?
                .into_iter()
                .map(|(id, similarity)| evernook_memory::VectorHit { id, similarity })
                .collect()
        } else {
            Vec::new()
        };
        // Egress selects a disclosure view. It is not permission to send a
        // query to a model. Each remote task requires its own request flag.
        let remote = args["remote_rerank"] == true && args["egress"] != false;
        if router.selected("rerank", 0, !remote).is_none() {
            return evernook_memory::context_scored(&self.ledger, token, args, &hits);
        }
        let ceiling = validate_context(&self.ledger, token, args)?;
        if router.selected("rerank", ceiling, !remote).is_none() {
            return evernook_memory::context_scored(&self.ledger, token, args, &hits);
        }
        let reranker = crate::rerank_bridge::ModelReranker::new(
            self,
            crate::Caller::token_with_egress(token, remote && ceiling == 0),
            ceiling,
        );
        evernook_memory::context_with_reranker(&self.ledger, token, args, &hits, &reranker)
    }

    /// Select the HNSW storage precision (`"f32"`, `"f16"` or `"i8"`) for
    /// indexes built from now on. The default is `"f16"`. Published indexes
    /// with another precision stay searchable and are rebuilt from the cached
    /// float32 embeddings on the next tick, without any model calls.
    pub fn set_vector_quantization(&self, name: &str) -> Result<()> {
        let quant = Quantization::parse(name)?;
        *self
            .vectors
            .quantization
            .lock()
            .map_err(|_| "ann_unavailable")? = quant;
        Ok(())
    }

    pub fn vector_quantization(&self) -> Result<&'static str> {
        Ok(self.vectors.quantization()?.name())
    }

    /// Drop all cached in-memory ANN snapshots. Verified snapshots do not hold
    /// open OS file handles across calls (so purge can unlink `ann-*.usearch`
    /// on Windows without invoking this), but callers may use this hook to
    /// reclaim cached vector memory immediately.
    pub fn release_vector_files(&self) {
        self.vectors.cache.clear();
    }

    /// Candidate memory IDs only, in the same order as [`Self::vector_hits`].
    pub fn vector_ids(&self, token: &str, args: &Value) -> Result<Vec<String>> {
        Ok(self
            .vector_hits(token, args)?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    /// Visible `(memory_id, cosine similarity)` candidates, similarity in
    /// [-1, 1]. Each privacy partition is ranked by descending similarity and
    /// partitions are concatenated, Normal first: tiers may use different
    /// embedding models, so scores are only comparable within one partition.
    pub fn vector_hits(&self, token: &str, args: &Value) -> Result<Vec<(String, f32)>> {
        let ceiling = validate_context(&self.ledger, token, args)?;
        let query = args["query"].as_str().ok_or("invalid_arguments")?;
        if query.trim().is_empty() || credential_signal(query) {
            return Ok(vec![]);
        }
        let as_of = match args.get("as_of") {
            None | Some(Value::Null) => None,
            Some(value) => Some(timestamp(value.as_str().ok_or("invalid_timestamp")?)?),
        };
        let exclude = args["exclude_evidence"].as_str();
        let local_only = ceiling > 0 || args["remote_embedding"] != true;
        let router = self.state()?.router.clone();
        let mut results = vec![];
        for privacy in 0..=ceiling {
            let Some(provider) = router.selected("embedding", privacy, local_only) else {
                continue;
            };
            let space = Space::new(&self.ledger, provider, privacy);
            // A missing, corrupt or stale index must not trigger model calls.
            let Ok(index) = self.vectors.cache.load(&self.ledger, &space) else {
                continue;
            };
            let authorize_tier = |db: &Connection| {
                let owner = authorize(db, token, "recall")?;
                if privacy > 0 && !owner.scopes.contains("private") {
                    return Err("permission_denied".into());
                }
                Ok(())
            };
            self.ledger.read(authorize_tier)?;
            // An unavailable model or a mismatched vector falls back to lexical search.
            let hits = router
                .embed(provider, &[query], true, &|| {
                    self.ledger.read(authorize_tier).is_ok()
                })
                .and_then(|vectors| index.search(&vectors[0]))
                .unwrap_or_default();
            let keys = hits.iter().map(|hit| hit.0).collect::<Vec<_>>();
            let ids = self.ledger.read(|db| {
                authorize_tier(db)?;
                if keys.is_empty() {
                    return Ok(Vec::new());
                }
                let at = now();
                let keys_json = json!(keys).to_string();
                let mut ranked = if let Some(valid_at) = as_of.as_deref() {
                    let sql = format!(
                        "{} SELECT v.id,k.key FROM json_each(?4) k JOIN visible v ON v.seq=k.value
                        WHERE v.privacy=?5 AND v.kind IN ('episode','experience','insight')
                        ORDER BY k.key",
                        projection(db)?
                    );
                    let mut out = db
                        .prepare(&sql)?
                        .query_map(
                            params![ceiling, at, exclude, keys_json, privacy],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                        )?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let mut fact_stmt = db.prepare(
                        "SELECT m.id,m.slot,k.key FROM json_each(?1) k
                        JOIN memories m ON m.seq=k.value
                        WHERE m.privacy=?2 AND m.kind='fact' AND m.state='active'
                        ORDER BY k.key",
                    )?;
                    let fact_rows = fact_stmt
                        .query_map(params![keys_json, privacy], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, i64>(2)?,
                            ))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    for (id, slot, rank) in fact_rows {
                        let Some(effective) = fact_at(db, &slot, valid_at, &at, ceiling)? else {
                            continue;
                        };
                        if effective["id"] != id
                            || effective["privacy"] != privacy
                            || effective["body"].as_str().is_none_or(str::is_empty)
                            || matches!(
                                effective["action"].as_str(),
                                Some("close" | "retract" | "dispute")
                            )
                        {
                            continue;
                        }
                        if let Some(ex) = exclude {
                            let excluded = db
                                .prepare_cached(
                                    "SELECT 1 FROM memories m WHERE m.id=?1 AND (
                                        m.approval=?2
                                        OR EXISTS (SELECT 1 FROM refs WHERE memory=m.id AND evidence=?2)
                                        OR EXISTS (SELECT 1 FROM memory_basis WHERE memory=m.id AND evidence=?2)
                                    )",
                                )?
                                .exists(params![&id, ex])?;
                            if excluded {
                                continue;
                            }
                        }
                        out.push((id, rank));
                    }
                    out.sort_by_key(|(_, rank)| *rank);
                    out
                } else {
                    let sql = format!(
                        "{} SELECT v.id,k.key FROM json_each(?4) k JOIN visible v ON v.seq=k.value
                        WHERE v.privacy=?5 AND v.kind IN {KINDS} ORDER BY k.key",
                        projection(db)?
                    );
                    db.prepare(&sql)?
                        .query_map(
                            params![ceiling, at, exclude, keys_json, privacy],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                        )?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                ranked
                    .drain(..)
                    .map(|(id, rank)| {
                        let rank = usize::try_from(rank).map_err(|_| "ann_unavailable")?;
                        Ok((id, hits.get(rank).ok_or("ann_unavailable")?.1))
                    })
                    .collect::<Result<Vec<_>>>()
            })?;
            results.extend(ids);
        }
        Ok(results)
    }
}
