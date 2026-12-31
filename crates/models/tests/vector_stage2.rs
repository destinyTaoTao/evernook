//! Stage 2 ANN regression tests: similarity scores, quantization defaults and
//! rebuilds, incremental add/remove + churn threshold, legacy schema upgrade,
//! batched load behavior, and Windows purge / privacy invariants.
//! Synthetic vectors only; loopback mock server only.
use evernook_memory::propose;
use evernook_models::Models;
use evernook_storage::{Ledger, Result};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};
use tempfile::TempDir;

struct Server {
    address: SocketAddr,
    calls: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn spawn(mut response: impl FnMut(usize, &str, Value) -> Value + Send + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let seen = calls.clone();
        let stopped = stop.clone();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let mut socket = stream.unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut n = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                        break;
                    }
                    if let Some(num) = header.to_lowercase().strip_prefix("content-length:") {
                        n = num.trim().parse().unwrap();
                    }
                }
                let mut raw = vec![0; n];
                reader.read_exact(&mut raw).unwrap();
                let body: Value = serde_json::from_slice(&raw).unwrap();
                let response = response(seen.fetch_add(1, Ordering::SeqCst), &line, body);
                let raw = response.to_string();
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                    raw.len()
                );
                let _ = socket.write_all(wire.as_bytes());
            }
        });
        Self {
            address,
            calls,
            stop,
            worker: Some(worker),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    fn local(&self) -> Value {
        json!({"embedding":{"local":{"base_url":self.url(),"model":"fixture","json_mode":true,"thinking":false}}})
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

struct Book {
    ledger: Ledger,
    token: String,
    temp: TempDir,
}

impl Book {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let ledger = Ledger::create(temp.path().join("book"))?;
        let token = ledger.pair("fixture", &["capture", "recall", "private"])?;
        Ok(Self {
            ledger,
            token,
            temp,
        })
    }

    fn models(&self, providers: Value) -> Result<Models> {
        let path = self.temp.path().join("models.json");
        fs::write(&path, json!({"providers": providers}).to_string())?;
        Models::new(&Ledger::open(&self.ledger.root)?, Some(&path))
    }

    fn record(&self, slot: &str, text: &str, privacy: i64) -> Result<(String, String)> {
        let id = self.ledger.capture(
            &self.token,
            &json!({"session":"s","source":slot,"role":"user","text":text,"privacy":privacy}),
        )?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let memory = self.ledger.write(|db| {
            propose(
                db,
                &json!({
                    "kind":"episode","slot":slot,"text":text,"materialize":true,
                    "refs":[{"id":id,"start":0,"end":text.chars().count(),"quote":text}]
                }),
            )
        })?;
        Ok((id, memory))
    }

    fn indexes(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.ledger.root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "usearch"))
            .collect()
    }
}

fn embed_with(f: impl Fn(&str) -> Vec<f32> + Send + 'static) -> Server {
    Server::spawn(move |_, line, request| {
        assert!(line.starts_with("POST /v1/embeddings "));
        let inputs = request["input"].as_array().unwrap();
        json!({"data": inputs.iter().enumerate().map(|(i, item)| {
            json!({"index": i, "embedding": f(item.as_str().unwrap())})
        }).collect::<Vec<_>>()})
    })
}

fn angle_vector(text: &str) -> Vec<f32> {
    if text.contains("exact") {
        vec![2.0, 0.0, 0.0]
    } else if text.contains("close") {
        vec![0.6, 0.8, 0.0]
    } else if text.contains("ortho") {
        vec![0.0, 3.0, 0.0]
    } else if text.contains("opposite") {
        vec![-1.0, 0.0, 0.0]
    } else {
        vec![0.2, 0.98, 0.0]
    }
}

#[test]
fn vector_hits_returns_ordered_cosine_similarities_and_matches_vector_ids() -> Result<()> {
    let book = Book::new()?;
    let (src_exact, id_exact) = book.record("s1", "exact match item", 0)?;
    let (_, id_close) = book.record("s2", "close match item", 0)?;
    let (_, id_ortho) = book.record("s3", "ortho match item", 0)?;
    let (_, id_opposite) = book.record("s4", "opposite match item", 0)?;
    let server = embed_with(angle_vector);
    let models = book.models(server.local())?;

    assert_eq!(models.vector_quantization()?, "f16");
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 4})
    );

    let query = json!({"query": "exact query"});
    let hits = models.vector_hits(&book.token, &query)?;
    let ids = models.vector_ids(&book.token, &query)?;
    assert_eq!(
        hits.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        ids
    );
    assert_eq!(
        ids,
        vec![
            id_exact.clone(),
            id_close.clone(),
            id_ortho.clone(),
            id_opposite.clone()
        ]
    );
    let expected = [1.0_f32, 0.6, 0.0, -1.0];
    for ((_, score), want) in hits.iter().zip(expected) {
        assert!((-1.0..=1.0).contains(score), "out of range: {score}");
        assert!((score - want).abs() < 0.02, "got {score}, want {want}");
    }
    assert!(hits.windows(2).all(|w| w[0].1 >= w[1].1));

    // Excluding a source filters it in SQLite while preserving scores of the rest.
    let filtered = models.vector_hits(
        &book.token,
        &json!({"query": "exact query", "exclude_evidence": src_exact}),
    )?;
    assert_eq!(filtered.len(), 3);
    assert_eq!(filtered[0].0, id_close);
    assert!((filtered[0].1 - 0.6).abs() < 0.02);
    Ok(())
}

#[test]
fn quantization_defaults_to_f16_rebuilds_on_kind_or_dims_mismatch_and_keeps_f32_in_sqlite()
-> Result<()> {
    let book = Book::new()?;
    let dims = 64;
    for i in 0..40 {
        book.record(&format!("k{i}"), &format!("synthetic item {i}"), 0)?;
    }
    let server = embed_with(move |text| {
        let idx = text
            .split_whitespace()
            .last()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let mut v = vec![0.05_f32; dims];
        v[idx % dims] = 1.0;
        v[(idx * 7 + 3) % dims] = -0.5;
        v
    });
    let models = book.models(server.local())?;
    assert_eq!(models.vector_quantization()?, "f16");
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 40})
    );
    let calls_after_initial = server.calls();
    assert!(calls_after_initial > 0);

    // SQLite ann_embeddings stays authoritative float32 regardless of HNSW quantization.
    let (blob_len, quant, snap_dims): (i64, String, i64) = book.ledger.read(|db| {
        let blob_len: i64 = db.query_row(
            "SELECT length(vector) FROM ann_embeddings LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let (q, d): (String, i64) =
            db.query_row("SELECT quant, dims FROM ann_snapshots LIMIT 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        Ok((blob_len, q, d))
    })?;
    assert_eq!(blob_len, (dims * 4) as i64);
    assert_eq!(quant, "f16");
    assert_eq!(snap_dims, dims as i64);
    let f16_bytes = fs::metadata(&book.indexes()[0])?.len();

    // Switch to F32 via setter -> rebuilds without any new embedding API calls.
    models.set_vector_quantization("F32")?;
    assert_eq!(models.vector_quantization()?, "f32");
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 40})
    );
    assert_eq!(server.calls(), calls_after_initial);
    let f32_bytes = fs::metadata(&book.indexes()[0])?.len();
    assert!(
        f16_bytes < f32_bytes,
        "expected f16 ({f16_bytes}) < f32 ({f32_bytes})"
    );

    // Switch to I8 via ann-rebuild args -> rebuilds without model calls and shrinks further.
    assert_eq!(
        models.command("ann-rebuild", &json!({"quantization": "i8"}))?,
        json!({"indexed": 40})
    );
    assert_eq!(models.vector_quantization()?, "i8");
    assert_eq!(server.calls(), calls_after_initial);
    let i8_bytes = fs::metadata(&book.indexes()[0])?.len();
    assert!(
        i8_bytes < f16_bytes,
        "expected i8 ({i8_bytes}) < f16 ({f16_bytes})"
    );

    // Invalid quantization is rejected.
    assert_eq!(
        models.set_vector_quantization("bf16").unwrap_err().0,
        "invalid_quantization"
    );
    assert_eq!(
        models
            .command("ann-rebuild", &json!({"quantization": "bad"}))
            .unwrap_err()
            .0,
        "invalid_quantization"
    );

    // Corrupting snapshot metadata (kind or dims mismatch against `.usearch`)
    // causes queries to fall back safely and the next rebuild to repair it with 0 model calls.
    book.ledger
        .write(|db| Ok(db.execute("UPDATE ann_snapshots SET quant='f32'", [])?))?;
    assert!(
        models
            .vector_hits(&book.token, &json!({"query": "synthetic item 5"}))?
            .is_empty()
    );
    assert_eq!(server.calls(), calls_after_initial);
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 40})
    );
    assert_eq!(server.calls(), calls_after_initial);

    book.ledger
        .write(|db| Ok(db.execute("UPDATE ann_snapshots SET dims=128", [])?))?;
    assert!(
        models
            .vector_hits(&book.token, &json!({"query": "synthetic item 5"}))?
            .is_empty()
    );
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 40})
    );
    assert_eq!(server.calls(), calls_after_initial);

    let hits = models.vector_hits(&book.token, &json!({"query": "synthetic item 5"}))?;
    assert!(!hits.is_empty());
    assert!(hits[0].1 > 0.9);
    Ok(())
}

#[test]
fn incremental_add_remove_churn_rebuild_and_cold_reopen_noop() -> Result<()> {
    let book = Book::new()?;
    let dims = 32;
    let mut sources = Vec::new();
    let mut memories = Vec::new();
    for i in 0..20 {
        let (src, mem) = book.record(&format!("m{i}"), &format!("topic {i}"), 0)?;
        sources.push(src);
        memories.push(mem);
    }
    let server = embed_with(move |text| {
        let idx = text
            .split_whitespace()
            .last()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let mut v = vec![0.0_f32; dims];
        v[idx % dims] = 1.0;
        v[(idx + 1) % dims] = 0.25;
        v
    });
    let models = book.models(server.local())?;
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 20})
    );
    let calls_initial = server.calls();

    // Cold reopen on an already-published valid index is a no-op (0 model calls, file untouched).
    let path = book.indexes().pop().unwrap();
    let digest_before: Vec<u8> = book.ledger.read(|db| {
        Ok(db.query_row("SELECT digest FROM ann_snapshots LIMIT 1", [], |r| r.get(0))?)
    })?;
    let reopened = book.models(server.local())?;
    assert_eq!(
        reopened.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 20})
    );
    assert_eq!(server.calls(), calls_initial);
    let digest_after: Vec<u8> = book.ledger.read(|db| {
        Ok(db.query_row("SELECT digest FROM ann_snapshots LIMIT 1", [], |r| r.get(0))?)
    })?;
    assert_eq!(digest_before, digest_after);

    // Incremental add: add 2 new items -> only those 2 are embedded and patched into live index.
    let (_, added_a) = book.record("m20", "topic 20", 0)?;
    let (_, added_b) = book.record("m21", "topic 21", 0)?;
    assert_eq!(
        reopened.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 22})
    );
    assert_eq!(server.calls(), calls_initial + 1);
    let churn: i64 = book.ledger.read(|db| {
        Ok(db.query_row("SELECT churn FROM ann_snapshots LIMIT 1", [], |r| r.get(0))?)
    })?;
    assert_eq!(churn, 0);
    let hit_a = reopened.vector_hits(&book.token, &json!({"query": "topic 20"}))?;
    assert_eq!(hit_a[0].0, added_a);
    assert!(hit_a[0].1 > 0.99);
    let hit_b = reopened.vector_hits(&book.token, &json!({"query": "topic 21"}))?;
    assert_eq!(hit_b[0].0, added_b);
    assert!(hit_b[0].1 > 0.99);
    let calls_before_remove = server.calls();

    // Incremental remove (small churn: 1 removal of 22 -> churn = 1, 1*4 <= 21 -> live patch, 0 model calls).
    book.ledger.hide(&sources[0], false)?;
    assert_eq!(
        reopened.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 21})
    );
    assert_eq!(server.calls(), calls_before_remove);
    let churn_after_one: i64 = book.ledger.read(|db| {
        Ok(db.query_row("SELECT churn FROM ann_snapshots LIMIT 1", [], |r| r.get(0))?)
    })?;
    assert_eq!(churn_after_one, 1);
    let cached_rows: i64 = book
        .ledger
        .read(|db| Ok(db.query_row("SELECT count(*) FROM ann_embeddings", [], |r| r.get(0))?))?;
    assert_eq!(cached_rows, 21);

    // Large churn (>20% removed) triggers a full rebuild and resets churn to 0.
    for src in &sources[1..8] {
        book.ledger.hide(src, false)?;
    }
    assert_eq!(
        reopened.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 14})
    );
    assert_eq!(server.calls(), calls_before_remove);
    let churn_reset: i64 = book.ledger.read(|db| {
        Ok(db.query_row("SELECT churn FROM ann_snapshots LIMIT 1", [], |r| r.get(0))?)
    })?;
    assert_eq!(churn_reset, 0);

    // `release_vector_files` drops cached snapshots; subsequent queries reload from disk cleanly.
    reopened.release_vector_files();
    assert!(path.exists());
    let hits_reloaded = reopened.vector_hits(&book.token, &json!({"query": "topic 10"}))?;
    assert_eq!(hits_reloaded[0].0, memories[10]);
    assert!(hits_reloaded[0].1 > 0.99);

    // Purge deletes `ann-*.usearch` even while a snapshot is warm in `reopened` (no Windows file lock).
    book.ledger.hide(&sources[10], true)?;
    assert!(book.indexes().is_empty());
    assert!(
        reopened
            .vector_hits(&book.token, &json!({"query": "topic 11"}))?
            .is_empty()
    );
    Ok(())
}

#[test]
fn secret_memories_are_never_indexed_and_private_never_uses_remote_embedding() -> Result<()> {
    let book = Book::new()?;
    book.ledger.init_vault("synthetic fixture passphrase")?;
    let (_, norm_id) = book.record("norm", "exact ordinary note", 0)?;
    let (_, priv_id) = book.record("priv", "exact private note", 1)?;
    // Secret capture uses privacy=2; verify it never reaches the embedding server or ANN.
    book.ledger.capture(
        &book.token,
        &json!({"session":"s","source":"sec","role":"user","text":"secret material","privacy":2}),
    )?;
    let server = Server::spawn(|_, line, request| {
        assert!(line.starts_with("POST /v1/embeddings "));
        let inputs = request["input"].as_array().unwrap();
        for item in inputs {
            let text = item.as_str().unwrap();
            assert!(!text.contains("secret material"));
        }
        json!({"data": inputs.iter().enumerate().map(|(i, item)| {
            json!({"index": i, "embedding": angle_vector(item.as_str().unwrap())})
        }).collect::<Vec<_>>()})
    });
    let models = book.models(server.local())?;
    assert_eq!(
        models.command("ann-rebuild", &json!({"private": false}))?,
        json!({"indexed": 1})
    );
    assert_eq!(
        models.command("ann-rebuild", &json!({"private": true}))?,
        json!({"indexed": 1})
    );
    assert_eq!(book.indexes().len(), 2);

    // Normal+Private local recall returns both tiers with scores; egress recall returns Normal only.
    let both = models.vector_hits(&book.token, &json!({"query": "exact", "egress": false}))?;
    assert_eq!(both.len(), 2);
    assert_eq!(both[0].0, norm_id);
    assert_eq!(both[1].0, priv_id);
    assert!(both[0].1 > 0.99 && both[1].1 > 0.99);

    let egress_only = models.vector_hits(&book.token, &json!({"query": "exact"}))?;
    assert_eq!(egress_only.len(), 1);
    assert_eq!(egress_only[0].0, norm_id);

    // Remote-only embedding provider must never be selected for Private rebuilds.
    let remote_path = book.temp.path().join("remote-models.json");
    fs::write(
        &remote_path,
        json!({
            "providers": {
                "embedding": {
                    "remote": {"base_url": "https://synthetic.invalid", "model": "fixture", "remote": true}
                }
            },
            "remote_tasks": ["embedding"]
        })
        .to_string(),
    )?;
    let remote_models = Models::new(&Ledger::open(&book.ledger.root)?, Some(&remote_path))?;
    assert_eq!(
        remote_models
            .command("ann-rebuild", &json!({"private": true}))
            .unwrap_err()
            .0,
        "embedding_unconfigured"
    );
    Ok(())
}

#[test]
fn legacy_v062_f32_snapshot_is_searchable_then_rebuilds_to_f16_without_model_calls() -> Result<()> {
    use sha2::{Digest, Sha256};
    let book = Book::new()?;
    let (_, id_exact) = book.record("leg1", "exact legacy note", 0)?;
    let (_, id_ortho) = book.record("leg2", "ortho legacy note", 0)?;
    let server = embed_with(angle_vector);

    // Build an F32 index first, then downgrade the schema/metadata to v0.6.2 shape.
    let builder = book.models(server.local())?;
    builder.set_vector_quantization("f32")?;
    assert_eq!(
        builder.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 2})
    );
    let calls_after_build = server.calls();
    let index_path = book.indexes().pop().unwrap();
    let f32_bytes = fs::read(&index_path)?;
    let digest = Sha256::digest(&f32_bytes);
    book.ledger.write(|db| {
        let space: String =
            db.query_row("SELECT space FROM ann_snapshots LIMIT 1", [], |r| r.get(0))?;
        db.execute_batch(
            "DROP TABLE ann_snapshots;
            CREATE TABLE ann_snapshots(
                space TEXT PRIMARY KEY, epoch INTEGER NOT NULL, digest BLOB NOT NULL);",
        )?;
        db.execute(
            "INSERT INTO ann_snapshots VALUES(?, 0, ?)",
            rusqlite::params![space, digest.as_slice()],
        )?;
        Ok(())
    })?;

    // Open a fresh default-F16 controller: legacy F32 file stays searchable immediately.
    let fresh = book.models(server.local())?;
    assert_eq!(fresh.vector_quantization()?, "f16");
    let hits = fresh.vector_hits(&book.token, &json!({"query": "exact"}))?;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].0, id_exact);
    assert_eq!(hits[1].0, id_ortho);
    assert!(hits[0].1 > 0.99);
    assert!(hits[1].1.abs() < 0.02);
    let calls_after_query = server.calls();
    assert_eq!(calls_after_query, calls_after_build + 1);

    // Next rebuild upgrades the legacy snapshot to F16 from cached SQLite f32 embeddings (0 model calls).
    assert_eq!(
        fresh.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 2})
    );
    assert_eq!(server.calls(), calls_after_query);
    let (quant, dims): (String, i64) = book.ledger.read(|db| {
        Ok(
            db.query_row("SELECT quant, dims FROM ann_snapshots LIMIT 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?,
        )
    })?;
    assert_eq!(quant, "f16");
    assert_eq!(dims, 3);
    Ok(())
}

#[test]
fn pooled_single_reader_concurrent_tick_vectors_and_vector_hits_never_deadlocks_and_preserves_cache()
-> Result<()> {
    let book = Book::new()?;
    let dims = 16;
    for i in 0..12 {
        book.record(&format!("seed{i}"), &format!("synthetic topic {i}"), 0)?;
    }
    let fail_dims = Arc::new(AtomicBool::new(false));
    let fail_ref = fail_dims.clone();
    let server = Server::spawn(move |_, line, request| {
        assert!(line.starts_with("POST /v1/embeddings "));
        let inputs = request["input"].as_array().unwrap();
        let bad = fail_ref.load(Ordering::SeqCst);
        json!({"data": inputs.iter().enumerate().map(|(i, item)| {
            let text = item.as_str().unwrap();
            let v = if bad && text.contains("bad-dims") {
                vec![1.0_f32, 0.0]
            } else {
                let idx = text
                    .split_whitespace()
                    .last()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut vec = vec![0.05_f32; dims];
                vec[idx % dims] = 1.0;
                vec
            };
            json!({"index": i, "embedding": v})
        }).collect::<Vec<_>>()})
    });
    let cfg_path = book.temp.path().join("pooled-models.json");
    fs::write(&cfg_path, json!({"providers": server.local()}).to_string())?;
    let pooled = Ledger::open_pooled(&book.ledger.root, 1)?;
    let models = Arc::new(Models::new(&pooled, Some(&cfg_path))?);
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 12})
    );

    // Concurrent `ann-rebuild` / `tick` + `vector_hits` + `release_vector_files`
    // on a single-reader pool (`open_pooled(root, 1)`) must complete cleanly
    // without AB-BA deadlock.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let models_bg = models.clone();
    let models_q = models.clone();
    let token_q = book.token.clone();
    let ledger_w = pooled.clone();
    let token_w = book.token.clone();

    let driver = thread::spawn(move || -> Result<()> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_q = stop.clone();
        let reader = thread::spawn(move || -> Result<()> {
            for round in 0..40 {
                if round % 5 == 0 {
                    models_q.release_vector_files();
                }
                let hits =
                    models_q.vector_hits(&token_q, &json!({"query": "synthetic topic 3"}))?;
                // Cache must never serve corrupted/empty results while valid index exists.
                assert!(!hits.is_empty(), "round {round} returned empty hits");
            }
            stop_q.store(true, Ordering::SeqCst);
            Ok(())
        });
        let mut added = 0usize;
        while !stop.load(Ordering::SeqCst) && added < 6 {
            let slot = format!("inc{added}");
            let text = format!("synthetic topic {}", 20 + added);
            let ev = ledger_w.capture(
                &token_w,
                &json!({"session":"s","source":slot,"role":"user","text":text,"privacy":0}),
            )?["id"]
                .as_str()
                .unwrap()
                .to_owned();
            ledger_w.write(|db| {
                propose(
                    db,
                    &json!({
                        "kind":"episode","slot":slot,"text":text,"materialize":true,
                        "refs":[{"id":ev,"start":0,"end":text.chars().count(),"quote":text}]
                    }),
                )
            })?;
            let _ = models_bg.tick();
            let _ = models_bg.command("ann-rebuild", &json!({}));
            added += 1;
        }
        reader.join().unwrap()?;
        Ok(())
    });
    let waiter = thread::spawn(move || {
        let _ = done_tx.send(driver.join().unwrap());
    });
    done_rx
        .recv_timeout(Duration::from_secs(15))
        .expect("concurrent tick_vectors + vector_hits deadlocked on 1-reader pool")?;
    waiter.join().unwrap();

    // If a subsequent incremental rebuild fails (e.g. dimension mismatch), the
    // existing cached snapshot remains valid and serves hits without corruption.
    fail_dims.store(true, Ordering::SeqCst);
    book.record("bad", "bad-dims synthetic topic 99", 0)?;
    assert_eq!(
        models.command("ann-rebuild", &json!({})).unwrap_err().0,
        "embedding_space_changed"
    );
    let still_valid = models.vector_hits(&book.token, &json!({"query": "synthetic topic 3"}))?;
    assert!(!still_valid.is_empty());

    // Purge succeeds cleanly on the 1-reader pool without WAL-pinning errors.
    let any_ev: String =
        pooled.read(|db| Ok(db.query_row("SELECT id FROM evidence LIMIT 1", [], |r| r.get(0))?))?;
    pooled.hide(&any_ev, true)?;
    assert!(
        models
            .vector_hits(&book.token, &json!({"query": "synthetic topic 3"}))?
            .is_empty()
    );
    pooled.close_pool();
    Ok(())
}

#[test]
fn vector_hits_respects_as_of_for_facts_changed_after_as_of() -> Result<()> {
    let book = Book::new()?;
    let ev1 = book.ledger.capture(
        &book.token,
        &json!({"session":"s","source":"f1","role":"user","text":"旧址位于北苑东街","privacy":0}),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let f1 = book.ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind":"fact","slot":"office.addr","action":"assert","text":"旧址位于北苑东街",
                "valid_at":"2025-01-01T00:00:00Z",
                "refs":[{"id":ev1,"start":0,"end":8,"quote":"旧址位于北苑东街"}]
            }),
        )
    })?;
    evernook_memory::owner(
        &book.ledger,
        "owner_decide",
        &json!({"id": f1, "accept": true}),
    )?;

    let server = embed_with(|text| {
        if text.contains("北苑") || text.contains("地址") {
            vec![1.0, 0.0, 0.0]
        } else {
            vec![0.9, 0.435_89, 0.0]
        }
    });
    let models = book.models(server.local())?;
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 1})
    );

    // Change the fact effective 2025-06-01 (after our historical `as_of`).
    let ev2 = book.ledger.capture(
        &book.token,
        &json!({"session":"s","source":"f2","role":"user","text":"新址搬到南山大道","privacy":0}),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let f2 = book.ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind":"fact","slot":"office.addr","action":"change","target":f1,
                "text":"新址搬到南山大道","valid_at":"2025-06-01T00:00:00Z",
                "refs":[{"id":ev2,"start":0,"end":8,"quote":"新址搬到南山大道"}]
            }),
        )
    })?;
    evernook_memory::owner(
        &book.ledger,
        "owner_decide",
        &json!({"id": f2, "accept": true}),
    )?;

    // Current view (no as_of) excludes superseded f1 (still in pre-rebuild ANN).
    assert!(
        models
            .vector_hits(&book.token, &json!({"query": "地址"}))?
            .is_empty()
    );
    // Point-in-time query before the 2025-06-01 change still returns f1!
    let past_hits = models.vector_hits(
        &book.token,
        &json!({"query": "地址", "as_of": "2025-03-01T00:00:00Z"}),
    )?;
    assert_eq!(past_hits.len(), 1);
    assert_eq!(past_hits[0].0, f1);
    // Timezone offset in as_of is normalized identically to recall.
    let offset_hits = models.vector_hits(
        &book.token,
        &json!({"query": "地址", "as_of": "2025-03-01T08:00:00+08:00"}),
    )?;
    assert_eq!(offset_hits.len(), 1);
    assert_eq!(offset_hits[0].0, f1);
    // Excluding ev1 filters out f1 even with as_of.
    assert!(
        models
            .vector_hits(
                &book.token,
                &json!({"query": "地址", "as_of": "2025-03-01T00:00:00Z", "exclude_evidence": ev1})
            )?
            .is_empty()
    );
    // Point-in-time query after the change does not return f1.
    assert!(
        models
            .vector_hits(
                &book.token,
                &json!({"query": "地址", "as_of": "2025-07-01T00:00:00Z"})
            )?
            .is_empty()
    );

    // After rebuilding ANN (now indexing f2), querying before f2.valid must NOT
    // leak post-as_of f2, while querying after f2.valid returns f2.
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed": 1})
    );
    assert!(
        models
            .vector_hits(
                &book.token,
                &json!({"query": "地址", "as_of": "2025-03-01T00:00:00Z"})
            )?
            .is_empty()
    );
    let after_hits = models.vector_hits(
        &book.token,
        &json!({"query": "地址", "as_of": "2025-07-01T00:00:00Z"}),
    )?;
    assert_eq!(after_hits.len(), 1);
    assert_eq!(after_hits[0].0, f2);
    Ok(())
}
