//! Stage 3 consolidation tests: reconciliation pre-fetch (semantic + entity
//! graph), deterministic pre-proposal deduplication (normalized text + high
//! cosine >= 0.95 with exact-code guard), optional dream contradiction
//! reflection, and compact prompt profile for small local models.
//! All HTTP traffic stays on loopback mock servers; no live APIs are called.
#[allow(dead_code)]
#[path = "workflow/fixture.rs"]
mod fixture;

use evernook_memory::{owner, propose};
use evernook_models::{Caller, Models};
use evernook_storage::{Ledger, Result};
use fixture::{Book, episode, run};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Clone, Debug)]
struct Captured {
    path: String,
    body: Value,
}

enum Reply {
    Json(Value),
    Status(u16, String),
}

struct MockServer {
    addr: SocketAddr,
    calls: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Captured>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl MockServer {
    fn spawn(mut handler: impl FnMut(usize, &Captured) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&calls);
        let s = Arc::clone(&seen);
        let st = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                if st.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut socket) = stream else {
                    continue;
                };
                let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                let mut len = 0usize;
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" {
                        break;
                    }
                    if let Some(v) = hdr.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut raw = vec![0u8; len];
                if len > 0 && reader.read_exact(&mut raw).is_err() {
                    continue;
                }
                let body = if raw.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&raw).unwrap_or(Value::Null)
                };
                let cap = Captured { path, body };
                let idx = c.fetch_add(1, Ordering::SeqCst);
                s.lock().unwrap().push(cap.clone());
                let wire = match handler(idx, &cap) {
                    Reply::Json(v) => {
                        let txt = v.to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{txt}",
                            txt.len()
                        )
                    }
                    Reply::Status(code, body) => format!(
                        "HTTP/1.1 {code} Err\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                };
                let _ = socket.write_all(wire.as_bytes());
            }
        });
        Self {
            addr,
            calls,
            seen,
            stop,
            worker: Some(worker),
        }
    }
    fn v1(&self) -> String {
        format!("http://{}/v1", self.addr)
    }
    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn requests(&self) -> Vec<Captured> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        if let Some(handle) = self.worker.take() {
            let result = handle.join();
            if !thread::panicking() {
                result.unwrap();
            }
        }
    }
}

fn approve_fact(
    ledger: &Ledger,
    token: &str,
    slot: &str,
    text: &str,
    privacy: i64,
) -> Result<(String, String)> {
    let ev = ledger.capture(
        token,
        &json!({
            "session": "seed",
            "source": format!("{slot}.{privacy}"),
            "role": "user",
            "text": text,
            "privacy": privacy
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mem_id = ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": slot,
                "text": text,
                "action": "assert",
                "privacy": privacy,
                "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}]
            }),
        )
    })?;
    owner(
        ledger,
        "owner_decide",
        &json!({"id": mem_id, "accept": true}),
    )?;
    Ok((mem_id, ev))
}

fn chat_ok(payload: Value) -> Reply {
    Reply::Json(json!({"choices":[{"message":{"content":payload.to_string()}}]}))
}

fn user_input(req: &Captured) -> Value {
    serde_json::from_str(req.body["messages"][1]["content"].as_str().unwrap()).unwrap()
}

#[test]
fn semantic_prefetch_recovers_paraphrased_older_fact_beyond_recent_12_and_isolates_private()
-> Result<()> {
    let book = Book::new()?;
    // Older Normal fact outside the recent-12 window, with ZERO lexical overlap
    // with the later Chinese paraphrase.
    let (old_editor, _) = approve_fact(
        &book.ledger,
        &book.token,
        "editor",
        "Primary code editor is Neovim.",
        0,
    )?;
    // Older Private fact with the same semantic topic — must NEVER enter Normal context.
    let (private_editor, _) = approve_fact(
        &book.ledger,
        &book.token,
        "private_editor",
        "Private editor is Helix.",
        1,
    )?;
    for i in 0..12 {
        approve_fact(
            &book.ledger,
            &book.token,
            &format!("recent_{i}"),
            &format!("常规记录条目编号 {i}。"),
            0,
        )?;
    }

    // Mock embedding server: editor-related texts map to [1, 0], others to [0, 1].
    let embed_server = MockServer::spawn(|_, req| {
        assert_eq!(req.path, "/v1/embeddings");
        let inputs = req.body["input"].as_array().unwrap();
        let data: Vec<Value> = inputs
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let s = text.as_str().unwrap();
                let vec = if s.contains("Neovim") || s.contains("Helix") {
                    json!([1.0, 0.0, 0.0])
                } else if s.contains("写代码") || s.contains("Zed") {
                    // Cosine 0.80 with Neovim (>= 0.55 prefetch, < 0.95 dedup).
                    json!([0.8, 0.6, 0.0])
                } else {
                    json!([0.0, 0.0, 1.0])
                };
                json!({"index": i, "embedding": vec})
            })
            .collect();
        Reply::Json(json!({"data": data}))
    });

    let old_id = old_editor.clone();
    let priv_id = private_editor.clone();
    let chat_server = MockServer::spawn(move |_, req| {
        let input = user_input(req);
        let heads = input["fact_heads"].as_array().unwrap();
        assert_eq!(heads.len(), 12);
        assert!(
            heads.iter().any(|h| h["id"] == old_id),
            "older paraphrased fact must be pre-fetched into fact_heads"
        );
        assert!(
            !heads.iter().any(|h| h["id"] == priv_id),
            "private fact must never leak into normal fact_heads"
        );
        let src = &input["sources"][0];
        chat_ok(json!({
            "drafts": [{
                "kind": "fact",
                "slot": "editor",
                "action": "change",
                "target": old_id,
                "text": "主力写代码工具已换成 Zed。",
                "sources": [{"id": src["id"], "quote": src["text"]}]
            }]
        }))
    });

    let models = book.models(json!({
        "micro": {"local": {"protocol": "openai", "base_url": chat_server.v1(), "model": "chat"}},
        "embedding": {"local": {"protocol": "openai", "base_url": embed_server.v1(), "model": "emb"}}
    }))?;
    // Populate ann_embeddings for both tiers so semantic pre-fetch can score older facts.
    models.command("ann-rebuild", &json!({"private": false}))?;
    models.command("ann-rebuild", &json!({"private": true}))?;

    // Paraphrased Normal update with zero shared tokens with "Primary code editor is Neovim."
    book.capture("update", "最近写代码的主力工具换成 Zed 了。", 0)?;
    book.end()?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(chat_server.calls(), 1);
    assert_eq!(
        book.count(
            "SELECT count(*) FROM memories WHERE kind='fact' AND slot='editor' AND action='change' AND state='pending'"
        )?,
        1
    );
    Ok(())
}

#[test]
fn entity_graph_prefetch_recovers_older_fact_by_alias_and_isolates_privacy() -> Result<()> {
    let book = Book::new()?;
    let (old_normal, _) = approve_fact(
        &book.ledger,
        &book.token,
        "atlas_lead",
        "阿岚负责星图服务。",
        0,
    )?;
    let (old_private, _) = approve_fact(
        &book.ledger,
        &book.token,
        "priv_atlas",
        "私密星图密钥轮换周期为九十天。",
        1,
    )?;
    for i in 0..12 {
        approve_fact(
            &book.ledger,
            &book.token,
            &format!("other_{i}"),
            &format!("其他日常项目事项 {i}。"),
            0,
        )?;
    }
    // v3 entity graph tables already exist via migration (use IF NOT EXISTS for standalone safety).
    book.sql(
        "CREATE TABLE IF NOT EXISTS entities(id TEXT PRIMARY KEY, canonical TEXT NOT NULL, kind TEXT NOT NULL, privacy INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS entity_aliases(entity TEXT NOT NULL, alias TEXT NOT NULL, memory TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS entity_mentions(entity TEXT NOT NULL, memory TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS entity_edges(src TEXT NOT NULL, predicate TEXT NOT NULL, dst TEXT NOT NULL, memory TEXT NOT NULL, valid_from TEXT, invalid_at TEXT, known_at TEXT, privacy INTEGER NOT NULL);",
    )?;
    book.ledger.write(|db| {
        db.execute(
            "INSERT OR IGNORE INTO entities VALUES('ent:norm', '星图服务', 'project', 0)",
            [],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO entity_aliases VALUES('ent:norm', 'AtlasCore', ?1)",
            [&old_normal],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO entity_mentions VALUES('ent:norm', ?1, 0, 4)",
            [&old_normal],
        )?;
        // Same alias on a Private entity must NEVER leak into Normal reconciliation.
        db.execute(
            "INSERT OR IGNORE INTO entities VALUES('ent:priv', '私密星图', 'project', 1)",
            [],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO entity_aliases VALUES('ent:priv', 'AtlasCore', ?1)",
            [&old_private],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO entity_mentions VALUES('ent:priv', ?1, 0, 4)",
            [&old_private],
        )?;
        Ok(())
    })?;

    let old_norm_id = old_normal.clone();
    let old_priv_id = old_private.clone();
    let chat = MockServer::spawn(move |_, req| {
        let input = user_input(req);
        let heads = input["fact_heads"].as_array().unwrap();
        assert_eq!(heads.len(), 12);
        assert!(heads.iter().any(|h| h["id"] == old_norm_id));
        assert!(!heads.iter().any(|h| h["id"] == old_priv_id));
        let src = &input["sources"][0];
        chat_ok(json!({
            "drafts": [{
                "kind": "fact",
                "slot": "atlas_lead",
                "action": "change",
                "target": old_norm_id,
                "text": "AtlasCore 现在由青禾接手。",
                "sources": [{"id": src["id"], "quote": src["text"]}]
            }]
        }))
    });

    // No embedding model configured — purely entity-graph reconciliation!
    let models = book.models(json!({
        "micro": {"local": {"protocol": "openai", "base_url": chat.v1(), "model": "chat"}}
    }))?;
    book.capture("e1", "AtlasCore 负责人改成了青禾。", 0)?;
    book.end()?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(
        book.count(
            "SELECT count(*) FROM memories WHERE kind='fact' AND slot='atlas_lead' AND action='change' AND state='pending'"
        )?,
        1
    );
    Ok(())
}

#[test]
fn withdrawn_fact_dependency_blocks_replay_even_if_current_sources_are_visible() -> Result<()> {
    let book = Book::new()?;
    let (fact, source) = approve_fact(
        &book.ledger,
        &book.token,
        "prior",
        "合成记录存放在东区。",
        0,
    )?;
    book.capture("new", "请核对本次资料。", 0)?;
    book.end()?;
    let ledger = book.ledger.clone();
    let chat = MockServer::spawn(move |_, req| {
        let input = user_input(req);
        assert_eq!(input["fact_heads"][0]["id"], fact);
        assert!(
            input["sources"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["id"] != source)
        );
        ledger.hide(&source, false).unwrap();
        Reply::Status(503, "{}".into())
    });
    let models = book.models(json!({
        "micro":{"local":{"protocol":"openai","base_url":chat.v1(),"model":"fixture"}}
    }))?;
    assert!(run(&models).is_err());
    assert_eq!(chat.calls(), 1);
    assert_eq!(book.count("SELECT count(*) FROM micro_processed")?, 0);
    Ok(())
}

#[test]
fn revisions_and_changed_assertions_survive_even_identical_embeddings() -> Result<()> {
    let book = Book::new()?;
    let prior = [
        ("amount", "预算为 1.5 万元", "预算为 15 万元"),
        ("temperature", "温度为 -5 度", "温度为 5 度"),
        ("date", "到访日期为 1/12", "到访日期为 11/2"),
        ("consent", "同意通知", "不同意通知"),
        ("direction", "集合点在东门", "集合点在西门"),
    ];
    let mut drafts = vec![];
    for (slot, before, after) in prior {
        let (id, _) = approve_fact(&book.ledger, &book.token, slot, before, 0)?;
        drafts.push(json!({"kind":"fact","slot":slot,"action":"correct","text":after,"target":id}));
    }
    for (slot, body) in [
        ("alternate", "预算为 150 万元"),
        ("weekday", "下周五到访"),
        ("opt_out", "不允许发送消息"),
        ("symbol", "折扣 -10%"),
    ] {
        drafts.push(json!({"kind":"fact","slot":slot,"text":body}));
    }
    let total = drafts.len() as i64;
    let text = drafts
        .iter()
        .map(|d| d["text"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("。");
    let chat = MockServer::spawn(move |_, req| {
        let input = user_input(req);
        let source = &input["sources"][0];
        for draft in &mut drafts {
            draft["sources"] = json!([{"id":source["id"],"quote":draft["text"]}]);
        }
        chat_ok(json!({"drafts":drafts}))
    });
    let embed = MockServer::spawn(|_, req| {
        let data = req.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, _)| json!({"index":i,"embedding":[1.,0.]}))
            .collect::<Vec<_>>();
        Reply::Json(json!({"data":data}))
    });
    let models = book.models(json!({
        "micro":{"local":{"base_url":chat.v1(),"model":"fixture"}},
        "embedding":{"local":{"base_url":embed.v1(),"model":"fixture"}}
    }))?;
    models.command("ann-rebuild", &json!({}))?;
    book.capture("updates", &text, 0)?;
    book.end()?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE kind='fact' AND state='pending'")?,
        total
    );
    Ok(())
}

#[test]
fn deterministic_dedup_drops_normalized_and_high_cosine_duplicates_while_protecting_codes()
-> Result<()> {
    let book = Book::new()?;
    let (editor_id, _) = approve_fact(&book.ledger, &book.token, "editor", "我平时用 Neovim。", 0)?;
    approve_fact(
        &book.ledger,
        &book.token,
        "office",
        "主办公地点在浦东张江。",
        0,
    )?;
    approve_fact(
        &book.ledger,
        &book.token,
        "crate_code",
        "仓库登记号为 CR-745。",
        0,
    )?;

    // Part A: normalized-text dedup with NO embedding provider.
    // Capture a fresh source for editor_same in session "s" so micro sees
    // the exact citation span of the active fact alongside a distinct new source.
    let same_span_text = "我平时用 Helix。";
    let same_span_ev = book.capture("same_span", same_span_text, 0)?;
    let same_span_id = book.ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "editor_same",
                "text": same_span_text,
                "action": "assert",
                "privacy": 0,
                "refs": [{"id": same_span_ev, "start": 0, "end": same_span_text.chars().count(), "quote": same_span_text}]
            }),
        )
    })?;
    owner(
        &book.ledger,
        "owner_decide",
        &json!({"id": same_span_id, "accept": true}),
    )?;

    let e_id = editor_id.clone();
    let s_id = same_span_id.clone();
    let s_ev = same_span_ev.clone();
    let norm_chat = MockServer::spawn(move |_, req| {
        let input = user_input(req);
        let sources = input["sources"].as_array().unwrap();
        let new_src = sources
            .iter()
            .find(|s| s["text"].as_str().unwrap().contains("Neovim"))
            .unwrap();
        chat_ok(json!({
            "drafts": [
                // 1. New assert duplicating active fact modulo punctuation/case -> duplicate_fact.
                {"kind": "fact", "slot": "editor_copy", "text": "我平时用neovim",
                 "sources": [{"id": new_src["id"], "quote": "我平时用 Neovim"}]},
                // 2. Revision restating existing fact from a DIFFERENT evidence source -> ALLOWED!
                {"kind": "fact", "slot": "editor", "action": "change", "target": e_id,
                 "text": "我平时用 Neovim",
                 "sources": [{"id": new_src["id"], "quote": "我平时用 Neovim"}]},
                // 3. Revision restating target modulo trailing period from the SAME citation span -> duplicate_fact_revision.
                {"kind": "fact", "slot": "editor_same", "action": "correct", "target": s_id,
                 "text": "我平时用 Helix",
                 "sources": [{"id": s_ev, "quote": "我平时用 Helix。"}]},
                // 4. Intra-batch duplicate asserts -> first kept, second dropped as duplicate_fact.
                {"kind": "fact", "slot": "hobby_a", "text": "周末喜欢骑行。",
                 "sources": [{"id": new_src["id"], "quote": "周末喜欢骑行"}]},
                {"kind": "fact", "slot": "hobby_b", "text": "周末喜欢骑行",
                 "sources": [{"id": new_src["id"], "quote": "周末喜欢骑行"}]}
            ]
        }))
    });
    let norm_models = book.models(json!({
        "micro": {"local": {"protocol": "openai", "base_url": norm_chat.v1(), "model": "chat"}}
    }))?;
    book.capture("n1", "我平时用 Neovim，周末喜欢骑行。", 0)?;
    book.end()?;
    assert_eq!(run(&norm_models)?, "completed");
    let reasons =
        norm_models.command("status", &json!({}))?["recent"][0]["rejection_reasons"].clone();
    assert_eq!(reasons["duplicate_fact"], 2);
    assert_eq!(reasons["duplicate_fact_revision"], 1);
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE state='pending' AND kind='fact' AND slot='editor' AND action='change'")?,
        1,
        "re-affirming a fact from a different evidence source must not be rejected as duplicate_fact_revision"
    );
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE state='pending' AND kind='fact' AND slot='editor_same'")?,
        0
    );
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE state='pending' AND kind='fact'")?,
        2
    );

    // Part B: high-cosine (>= 0.95) semantic dedup + exact alphanumeric code guard.
    let embed = MockServer::spawn(|_, req| {
        let inputs = req.body["input"].as_array().unwrap();
        let data: Vec<Value> = inputs
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let s = text.as_str().unwrap();
                let v = if s.contains("浦东") || s.contains("张江") {
                    // Paraphrased office location: cosine ~ 0.998 >= 0.95.
                    if s.contains("目前") {
                        json!([0.998, 0.063, 0.0, 0.0])
                    } else {
                        json!([1.0, 0.0, 0.0, 0.0])
                    }
                } else if s.contains("CR-745") || s.contains("CR-746") {
                    // Deliberately near-identical vector (cosine = 1.0) despite code change!
                    // Code guard must keep CR-746 rather than false-deduping it.
                    json!([0.0, 1.0, 0.0, 0.0])
                } else if s.contains("Neovim") {
                    json!([0.0, 0.0, 1.0, 0.0])
                } else {
                    json!([0.0, 0.0, 0.0, 1.0])
                };
                json!({"index": i, "embedding": v})
            })
            .collect();
        Reply::Json(json!({"data": data}))
    });
    let sem_chat = MockServer::spawn(|_, req| {
        let input = user_input(req);
        let src = &input["sources"][0];
        chat_ok(json!({
            "drafts": [
                // Semantic paraphrase of "主办公地点在浦东张江。" (cosine ~ 0.998) -> dropped!
                {"kind": "fact", "slot": "office_dup", "text": "目前在张江浦东办公。",
                 "sources": [{"id": src["id"], "quote": "目前在张江浦东办公"}]},
                // Different alphanumeric code CR-746 vs CR-745 (even at cosine 1.0) -> KEPT!
                {"kind": "fact", "slot": "crate_new", "text": "新仓库登记号为 CR-746。",
                 "sources": [{"id": src["id"], "quote": "新仓库登记号为 CR-746"}]},
                // Low-cosine new fact -> KEPT!
                {"kind": "fact", "slot": "sport", "text": "喜欢爬山。",
                 "sources": [{"id": src["id"], "quote": "喜欢爬山"}]}
            ]
        }))
    });
    let sem_models = book.models(json!({
        "micro": {"local": {"protocol": "openai", "base_url": sem_chat.v1(), "model": "chat"}},
        "embedding": {"local": {"protocol": "openai", "base_url": embed.v1(), "model": "emb"}}
    }))?;
    sem_models.command("ann-rebuild", &json!({}))?;
    book.capture(
        "n2",
        "目前在张江浦东办公，新仓库登记号为 CR-746，喜欢爬山。",
        0,
    )?;
    book.end()?;
    assert_eq!(run(&sem_models)?, "completed");
    let sem_reasons =
        sem_models.command("status", &json!({}))?["recent"][0]["rejection_reasons"].clone();
    assert_eq!(sem_reasons["duplicate_fact"], 1);
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE slot='office_dup'")?,
        0
    );
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE slot='crate_new' AND state='pending'")?,
        1
    );
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE slot='sport' AND state='pending'")?,
        1
    );
    Ok(())
}

#[test]
fn dream_reflection_surfaces_contradiction_as_pending_dispute_citing_both_sides() -> Result<()> {
    let book = Book::new()?;
    let (fact_a, ev_a) = approve_fact(&book.ledger, &book.token, "city_a", "我现在常住上海。", 0)?;
    let (fact_b, ev_b) = approve_fact(&book.ledger, &book.token, "city_b", "我现在常住北京。", 0)?;
    // Private fact must never appear in Normal reflection pass.
    approve_fact(
        &book.ledger,
        &book.token,
        "priv_city",
        "私密居住地在杭州。",
        1,
    )?;

    // 1. Default (`reflect: false`): dream runs 1 call per partition (Normal + Private = 2), 0 reflection calls.
    let no_reflect = MockServer::spawn(|_, _| chat_ok(json!({"drafts": []})));
    let models_off = book.models(json!({
        "dream": {"local": {"protocol": "openai", "base_url": no_reflect.v1(), "model": "dream"}}
    }))?;
    assert_eq!(
        models_off.command("run-dream", &json!({}))?["status"],
        "completed"
    );
    assert_eq!(no_reflect.calls(), 2);

    // 2. Opt-in (`reflect: true`): runs dream + reflection (with 400 schema fallback!),
    //    rejects one-sided & hallucinated-code items, emits pending dispute citing BOTH sides,
    //    and never auto-applies over fact_a.
    book.sql("DELETE FROM dream_partitions; UPDATE jobs SET finished=NULL, retry=NULL, lease=NULL, lease_until=NULL WHERE kind='dream';")?;
    let fa = fact_a.clone();
    let fb = fact_b.clone();
    let ea = ev_a.clone();
    let eb = ev_b.clone();
    let reflect_server = MockServer::spawn(move |index, req| {
        let sys = req.body["messages"][0]["content"].as_str().unwrap();
        if !sys.contains("contradictions") {
            // Main dream call (Normal on index 0, Private on index 3).
            assert!(sys.contains("Allowed kind values are soul"));
            return chat_ok(json!({"drafts": []}));
        }
        // Reflection calls on Normal partition (index 1 tests 400 schema fallback -> index 2 succeeds;
        // Private partition has only 1 active fact so reflection does not run there).
        let raw_user = req.body["messages"][1]["content"].as_str().unwrap();
        assert!(
            !raw_user.contains("杭州"),
            "private fact leaked to normal reflection"
        );
        if index == 1 {
            assert_eq!(req.body["response_format"]["type"], "json_schema");
            return Reply::Status(400, r#"{"error":"no_schema"}"#.into());
        }
        assert!(req.body.get("response_format").is_none());
        chat_ok(json!({
            "contradictions": [
                // Invalid: cites ONLY one side -> rejected (invalid_evidence).
                {
                    "target_id": fb,
                    "other_id": fa,
                    "text": "缺少另一侧证据的冲突。",
                    "sources": [
                        {"id": eb, "quote": "我现在常住北京。"},
                        {"id": eb, "quote": "常住北京"}
                    ]
                },
                // Invalid: hallucinated code XY-999 not in quotes -> rejected (unsupported_identifier).
                {
                    "target_id": fb,
                    "other_id": fa,
                    "text": "地址冲突涉及编号 XY-999。",
                    "sources": [
                        {"id": ea, "quote": "我现在常住上海。"},
                        {"id": eb, "quote": "我现在常住北京。"}
                    ]
                },
                // Valid: cites verbatim user evidence from BOTH sides -> pending dispute!
                {
                    "target_id": fa,
                    "other_id": fb,
                    "text": "常住城市存在矛盾：两条现行事实分别记录为上海与北京，请人工核实。",
                    "sources": [
                        {"id": ea, "quote": "我现在常住上海。"},
                        {"id": eb, "quote": "我现在常住北京。"}
                    ]
                }
            ]
        }))
    });
    let models_on = book.models(json!({
        "dream": {
            "local": {
                "protocol": "openai",
                "base_url": reflect_server.v1(),
                "model": "dream",
                "reflect": true
            }
        }
    }))?;
    assert_eq!(
        models_on.command("run-dream", &json!({}))?["status"],
        "completed"
    );
    // Normal dream (1) + Normal reflect 400 + fallback (2) + Private dream (1) = 4 calls.
    assert_eq!(reflect_server.calls(), 4);

    // Pending dispute proposal created targeting fact_a; original fact_a stays active (never auto-applied!).
    assert_eq!(
        book.count(
            "SELECT count(*) FROM memories WHERE kind='fact' AND slot='city_a' AND action='dispute' AND state='pending'"
        )?,
        1
    );
    assert_eq!(
        book.count(
            "SELECT count(*) FROM memories WHERE kind='fact' AND slot='city_a' AND action='assert' AND state='active'"
        )?,
        1
    );
    // Verify BOTH raw evidence IDs are cited in `refs` of the pending dispute.
    let cited: Vec<String> = book.ledger.read(|db| {
        let mut stmt = db.prepare(
            "SELECT r.evidence FROM refs r JOIN memories m ON m.id=r.memory
             WHERE m.kind='fact' AND m.action='dispute' AND m.state='pending'
             ORDER BY r.evidence",
        )?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    })?;
    let mut expected_refs = vec![ev_a.clone(), ev_b.clone()];
    expected_refs.sort();
    assert_eq!(cited, expected_refs);

    let reasons =
        models_on.command("status", &json!({}))?["recent"][0]["rejection_reasons"].clone();
    assert_eq!(reasons["invalid_evidence"], 1);
    assert_eq!(reasons["unsupported_identifier"], 1);

    // Re-running dream while that pending dispute is still open must NOT create a duplicate dispute.
    book.sql("DELETE FROM dream_partitions; UPDATE jobs SET finished=NULL, retry=NULL, lease=NULL, lease_until=NULL WHERE kind='dream';")?;
    let dup_reflect = MockServer::spawn(move |_, req| {
        let sys = req.body["messages"][0]["content"].as_str().unwrap();
        if !sys.contains("contradictions") {
            return chat_ok(json!({"drafts": []}));
        }
        chat_ok(json!({
            "contradictions": [{
                "target_id": fact_a,
                "other_id": fact_b,
                "text": "再次报告同一常住城市冲突。",
                "sources": [
                    {"id": ev_a, "quote": "我现在常住上海。"},
                    {"id": ev_b, "quote": "我现在常住北京。"}
                ]
            }]
        }))
    });
    let models_rerun = book.models(json!({
        "dream": {
            "local": {
                "protocol": "openai",
                "base_url": dup_reflect.v1(),
                "model": "dream",
                "reflect": true
            }
        }
    }))?;
    assert_eq!(
        models_rerun.command("run-dream", &json!({}))?["status"],
        "completed"
    );
    assert_eq!(
        book.count(
            "SELECT count(*) FROM memories WHERE kind='fact' AND slot='city_a' AND action='dispute' AND state='pending'"
        )?,
        1
    );
    assert_eq!(
        models_rerun.command("status", &json!({}))?["recent"][0]["rejection_reasons"]["duplicate_fact_revision"],
        1
    );
    Ok(())
}

#[test]
fn compact_prompt_profile_cuts_prompt_size_and_validates_per_task_options() -> Result<()> {
    let book = Book::new()?;
    let mut prompts: HashMap<&'static str, String> = HashMap::new();

    for (label, profile) in [("standard", None), ("compact", Some("compact"))] {
        book.capture(
            &format!("c_{label}"),
            &format!("测试提示词档位 {label}。"),
            0,
        )?;
        book.end()?;
        let srv_reply = MockServer::spawn(|_, req| {
            assert_eq!(req.path, "/api/chat");
            let user_str = req.body["messages"][1]["content"].as_str().unwrap();
            let input: Value = serde_json::from_str(user_str).unwrap();
            let src = &input["sources"][0];
            Reply::Json(json!({
                "message": {"content": json!({"drafts": [episode(src)]}).to_string()},
                "done_reason": "stop"
            }))
        });
        let mut route = json!({
            "protocol": "ollama",
            "base_url": srv_reply.base(),
            "model": "qwen2.5:3b"
        });
        if let Some(p) = profile {
            route["prompt_profile"] = json!(p);
        }
        let models = book.models(json!({"micro": {"local": route}}))?;
        assert_eq!(run(&models)?, "completed");
        let sent = srv_reply.requests();
        let sys = sent[0].body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        prompts.insert(label, sys);
    }
    assert!(
        prompts["compact"].len() * 100 < prompts["standard"].len() * 65,
        "compact ({}) should be < 65% of standard ({})",
        prompts["compact"].len(),
        prompts["standard"].len()
    );

    // Config validation: reject `prompt_profile` on embedding/rerank and `reflect: true` on non-dream.
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("cfg"))?;
    let file = temp.path().join("models.json");
    for invalid in [
        json!({"providers":{"embedding":{"local":{"protocol":"ollama","base_url":"http://127.0.0.1:11434","model":"bge","prompt_profile":"compact"}}}}),
        json!({"providers":{"rerank":{"local":{"protocol":"openai","base_url":"http://127.0.0.1:8080/v1","model":"r","prompt_profile":"compact"}}}}),
        json!({"providers":{"micro":{"local":{"protocol":"ollama","base_url":"http://127.0.0.1:11434","model":"q","reflect":true}}}}),
        json!({"providers":{"micro":{"local":{"protocol":"ollama","base_url":"http://127.0.0.1:11434","model":"q","prompt_profile":"unknown"}}}}),
    ] {
        fs::write(&file, serde_json::to_vec(&invalid)?)?;
        assert!(Models::new(&ledger, Some(&file)).is_err(), "{invalid}");
    }

    // Desktop settings: shared `prompt_profile: "compact"` + `reflect: true` works cleanly
    // across micro + dream (activating reflection on dream only) and persists across restart.
    let desktop = Models::desktop(&ledger)?;
    let cfg = json!({
        "mode": "local",
        "protocol": "ollama",
        "base_url": "http://127.0.0.1:11434",
        "model": "qwen2.5:3b",
        "key_env": "",
        "micro": true,
        "dream": true,
        "at": "21:00",
        "consent": false,
        "prompt_profile": "compact",
        "reflect": true
    });
    let saved = desktop.command("configure", &cfg)?;
    assert_eq!(saved["config"]["prompt_profile"], "compact");
    assert_eq!(saved["config"]["reflect"], true);
    let reopened = Models::desktop(&ledger)?;
    assert_eq!(
        reopened.command("model_status", &json!({}))?["config"]["prompt_profile"],
        "compact"
    );
    Ok(())
}

#[test]
fn prefetch_semantic_audits_before_egress_and_dedup_checks_lease() -> Result<()> {
    let book = Book::new()?;
    approve_fact(
        &book.ledger,
        &book.token,
        "editor",
        "Primary code editor is Neovim.",
        0,
    )?;
    for i in 0..12 {
        approve_fact(
            &book.ledger,
            &book.token,
            &format!("rec_{i}"),
            &format!("日常条目 {i}。"),
            0,
        )?;
    }

    let embed_calls = Arc::new(AtomicUsize::new(0));
    let embed_seen = Arc::clone(&embed_calls);
    let embed_server = MockServer::spawn(move |_, req| {
        embed_seen.fetch_add(1, Ordering::SeqCst);
        let inputs = req.body["input"].as_array().unwrap();
        let data: Vec<Value> = inputs
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let s = text.as_str().unwrap();
                let v = if s.contains("Neovim") || s.contains("写代码") {
                    json!([1.0, 0.0])
                } else {
                    json!([0.0, 1.0])
                };
                json!({"index": i, "embedding": v})
            })
            .collect();
        Reply::Json(json!({"data": data}))
    });

    // 1. Trigger blocking `run_inputs` must block `prefetch_semantic` BEFORE any
    //    `router.embed` call is sent (audit-before-send invariant, #67).
    let chat_noop = MockServer::spawn(|_, _| chat_ok(json!({"drafts": []})));
    let models = book.models(json!({
        "micro": {"local": {"protocol": "openai", "base_url": chat_noop.v1(), "model": "chat"}},
        "embedding": {"local": {"protocol": "openai", "base_url": embed_server.v1(), "model": "emb"}}
    }))?;
    models.command("ann-rebuild", &json!({}))?;
    let rebuild_calls = embed_calls.load(Ordering::SeqCst);

    book.capture("audit_guard", "最近写代码改成了别的工具。", 0)?;
    book.end()?;
    book.sql(
        "CREATE TRIGGER block_audit BEFORE INSERT ON run_inputs
         BEGIN SELECT RAISE(ABORT, 'audit_blocked'); END",
    )?;
    assert!(run(&models).is_err());
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        rebuild_calls,
        "prefetch_semantic must not send user evidence when run_inputs audit fails"
    );
    assert_eq!(chat_noop.calls(), 0);
    assert_eq!(book.count("SELECT count(*) FROM run_inputs")?, 0);

    // 2. Stealing the lease during the chat call must prevent `dedup_semantic`
    //    from calling `router.embed` (#67).
    book.sql("DROP TRIGGER block_audit; UPDATE jobs SET lease_until='2001-01-01'")?;
    let steal_ledger = Ledger::open(&book.ledger.root)?;
    let calls_at_chat = Arc::new(AtomicUsize::new(0));
    let calls_at_chat_w = Arc::clone(&calls_at_chat);
    let embed_for_chat = Arc::clone(&embed_calls);
    let chat_steal = MockServer::spawn(move |_, req| {
        calls_at_chat_w.store(embed_for_chat.load(Ordering::SeqCst), Ordering::SeqCst);
        steal_ledger
            .write(|db| {
                db.execute("UPDATE jobs SET lease='stolen-worker'", [])?;
                Ok(())
            })
            .unwrap();
        let input = user_input(req);
        let src = &input["sources"][0];
        chat_ok(json!({
            "drafts": [{
                "kind": "fact",
                "slot": "editor_dup",
                "text": "最近写代码改成了别的工具。",
                "sources": [{"id": src["id"], "quote": src["text"]}]
            }]
        }))
    });
    let models2 = book.models(json!({
        "micro": {"local": {"protocol": "openai", "base_url": chat_steal.v1(), "model": "chat"}},
        "embedding": {"local": {"protocol": "openai", "base_url": embed_server.v1(), "model": "emb"}}
    }))?;
    assert_eq!(run(&models2)?, "stale");
    assert_eq!(chat_steal.calls(), 1);
    // `prefetch_semantic` ran once (audited in `run_inputs` first), then after
    // lease was stolen during chat, `dedup_semantic` made ZERO embed calls.
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        calls_at_chat.load(Ordering::SeqCst),
        "dedup_semantic must skip router.embed when lease is no longer valid"
    );
    assert!(book.count("SELECT count(*) FROM run_inputs")? >= 1);
    Ok(())
}

#[test]
fn entity_related_ignores_suppressed_aliases_and_suppressed_or_future_edges() -> Result<()> {
    let book = Book::new()?;
    // Three older active Normal facts beyond the recent-12 window:
    let (via_hidden_alias, _) = approve_fact(
        &book.ledger,
        &book.token,
        "hidden_alias_fact",
        "代号甲的旧配置在西区。",
        0,
    )?;
    let (via_bad_edge, _) = approve_fact(
        &book.ledger,
        &book.token,
        "bad_edge_fact",
        "远端节点乙位于南区。",
        0,
    )?;
    let (via_good_edge, _) = approve_fact(
        &book.ledger,
        &book.token,
        "good_edge_fact",
        "正常邻居丙位于北区。",
        0,
    )?;
    // Backing memories for aliases/edges:
    let (hidden_mem, hidden_ev) = approve_fact(
        &book.ledger,
        &book.token,
        "suppressed_link_mem",
        "临时关联记录，稍后会撤回。",
        0,
    )?;
    let (visible_mem, _) = approve_fact(
        &book.ledger,
        &book.token,
        "visible_link_mem",
        "星港网关与正常邻居丙相通。",
        0,
    )?;
    for i in 0..12 {
        approve_fact(
            &book.ledger,
            &book.token,
            &format!("pad_{i}"),
            &format!("普通填充记录 {i}。"),
            0,
        )?;
    }

    book.ledger.write(|db| {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS entities(id TEXT PRIMARY KEY, canonical TEXT NOT NULL, kind TEXT NOT NULL, privacy INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS entity_aliases(entity TEXT NOT NULL, alias TEXT NOT NULL, memory TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS entity_mentions(entity TEXT NOT NULL, memory TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS entity_edges(src TEXT NOT NULL, predicate TEXT NOT NULL, dst TEXT NOT NULL, memory TEXT NOT NULL, valid_from TEXT, invalid_at TEXT, known_at TEXT, privacy INTEGER NOT NULL);",
        )?;
        // Entity 1: linked ONLY through an alias backed by `hidden_mem` (will be suppressed).
        db.execute(
            "INSERT INTO entities VALUES('ent:alias_target', '代号甲', 'project', 0)",
            [],
        )?;
        db.execute(
            "INSERT INTO entity_aliases VALUES('ent:alias_target', 'SuppressedAlias', ?1)",
            [&hidden_mem],
        )?;
        db.execute(
            "INSERT INTO entity_mentions VALUES('ent:alias_target', ?1, 0, 3)",
            [&via_hidden_alias],
        )?;

        // Seed entity `StarPort` mentioned by `visible_mem`.
        db.execute(
            "INSERT INTO entities VALUES('ent:seed', 'StarPort', 'project', 0)",
            [],
        )?;
        db.execute(
            "INSERT INTO entity_mentions VALUES('ent:seed', ?1, 0, 4)",
            [&visible_mem],
        )?;

        // Entity 2 (`via_bad_edge`): connected to `ent:seed` by (a) suppressed-memory edge,
        // (b) future valid_from/known_at edge, and (c) already-invalidated edge.
        db.execute(
            "INSERT INTO entities VALUES('ent:bad_neighbor', '远端节点乙', 'project', 0)",
            [],
        )?;
        db.execute(
            "INSERT INTO entity_mentions VALUES('ent:bad_neighbor', ?1, 0, 5)",
            [&via_bad_edge],
        )?;
        db.execute(
            "INSERT INTO entity_edges VALUES('ent:seed', 'links', 'ent:bad_neighbor', ?1, '2020-01-01T00:00:00Z', NULL, '2020-01-01T00:00:00Z', 0)",
            [&hidden_mem],
        )?;
        db.execute(
            "INSERT INTO entity_edges VALUES('ent:seed', 'future', 'ent:bad_neighbor', ?1, '2099-01-01T00:00:00Z', NULL, '2099-01-01T00:00:00Z', 0)",
            [&visible_mem],
        )?;
        db.execute(
            "INSERT INTO entity_edges VALUES('ent:seed', 'expired', 'ent:bad_neighbor', ?1, '2020-01-01T00:00:00Z', '2021-01-01T00:00:00Z', '2020-01-01T00:00:00Z', 0)",
            [&visible_mem],
        )?;

        // Entity 3 (`via_good_edge`): connected to `ent:seed` by an active visible edge.
        db.execute(
            "INSERT INTO entities VALUES('ent:good_neighbor', '正常邻居丙', 'project', 0)",
            [],
        )?;
        db.execute(
            "INSERT INTO entity_mentions VALUES('ent:good_neighbor', ?1, 0, 5)",
            [&via_good_edge],
        )?;
        db.execute(
            "INSERT INTO entity_edges VALUES('ent:seed', 'links', 'ent:good_neighbor', ?1, '2020-01-01T00:00:00Z', NULL, '2020-01-01T00:00:00Z', 0)",
            [&visible_mem],
        )?;
        Ok(())
    })?;

    // Suppress the backing evidence of `hidden_mem` (sets `evidence.hidden = 1`
    // without deleting `entity_aliases` or `entity_edges`).
    book.ledger.hide(&hidden_ev, false)?;

    let blocked_alias = via_hidden_alias.clone();
    let blocked_edge = via_bad_edge.clone();
    let allowed_edge = via_good_edge.clone();
    let chat = MockServer::spawn(move |_, req| {
        let input = user_input(req);
        let heads = input["fact_heads"].as_array().unwrap();
        assert!(
            !heads.iter().any(|h| h["id"] == blocked_alias),
            "suppressed alias must not pull older fact into prompt"
        );
        assert!(
            !heads.iter().any(|h| h["id"] == blocked_edge),
            "suppressed/future/expired edge must not pull older fact into prompt"
        );
        assert!(
            heads.iter().any(|h| h["id"] == allowed_edge),
            "visible active edge must still recover older fact"
        );
        chat_ok(json!({"drafts": []}))
    });
    let models = book.models(json!({
        "micro": {"local": {"protocol": "openai", "base_url": chat.v1(), "model": "chat"}}
    }))?;
    book.capture(
        "probe_links",
        "请检查 SuppressedAlias 与 StarPort 状态。",
        0,
    )?;
    book.end()?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(chat.calls(), 1);
    Ok(())
}

#[test]
fn hardening_rejects_malformed_rerank_tokens_credential_key_env_and_oversized_settings()
-> Result<()> {
    let book = Book::new()?;
    let models = Models::new(&book.ledger, None)?;
    // #66/#69 Low: malformed tokens must return `permission_denied`, never `invalid_text`.
    let long = "x".repeat(200);
    for bad_token in ["", "bad\0token", long.as_str()] {
        assert_eq!(
            models
                .rerank(Caller::token(bad_token), "query", &["doc".into()], 0)
                .unwrap_err()
                .0,
            "permission_denied"
        );
    }

    // #72 Low: AWS-key-shaped `key_env` rejected in `Provider::validate` and `Models::probe`.
    assert!(
        Models::probe(&json!({
            "protocol": "openai",
            "base_url": "http://127.0.0.1:9000/v1",
            "model": "m",
            "key_env": "AKIAIOSFODNN7EXAMPLE"
        }))
        .is_err()
    );

    // #69 Info: unused top-level `key_env` validated against `NAME` regex even when only `routes.*` used.
    let desktop = Models::desktop(&book.ledger)?;
    assert!(
        desktop
            .command(
                "configure",
                &json!({
                    "mode": "local",
                    "base_url": "",
                    "model": "",
                    "key_env": "not a valid env name",
                    "micro": false,
                    "dream": false,
                    "at": "21:00",
                    "consent": false,
                    "routes": {
                        "embedding": {
                            "mode": "local",
                            "protocol": "ollama",
                            "base_url": "http://127.0.0.1:11434",
                            "model": "bge-m3"
                        }
                    }
                })
            )
            .is_err()
    );

    // #74 Info: `Settings::save` rejects payloads exceeding `desktop_file`'s 8192 B limit.
    let long_path = format!("http://127.0.0.1:11434/{}", "a".repeat(1900));
    let huge_route = |proto: &str| {
        json!({
            "mode": "local",
            "protocol": proto,
            "base_url": long_path,
            "model": "m".repeat(200)
        })
    };
    assert!(
        desktop
            .command(
                "configure",
                &json!({
                    "mode": "local",
                    "base_url": long_path,
                    "model": "m".repeat(200),
                    "key_env": "",
                    "micro": true,
                    "dream": true,
                    "at": "21:00",
                    "consent": false,
                    "routes": {
                        "micro": huge_route("ollama"),
                        "dream": huge_route("ollama"),
                        "embedding": huge_route("ollama"),
                        "rerank": huge_route("openai")
                    }
                })
            )
            .is_err()
    );
    Ok(())
}
