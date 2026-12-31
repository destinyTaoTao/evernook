//! Stage 3 integration tests (synthetic data + loopback mock HTTP only):
//! - `ModelReranker` wired into `Models::context` (top-20 cap, reordering,
//!   timeout/error fallback to RRF, privacy routing, token checks).
//! - `ModelEntityExtractor` (dream/micro background routing, JSON-Schema + 400
//!   fallback, Ollama native protocol, strict verbatim span/quote validation,
//!   Private->local-only, Secret never dispatched, revocation & error fallback).
use evernook_memory::{RerankDoc, Reranker, propose};
use evernook_models::{Caller, Extraction, ModelReranker, Models};
use evernook_storage::{Ledger, Result};
use serde_json::{Value, json};
use std::{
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
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut n = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                    if let Some(num) = header.to_lowercase().strip_prefix("content-length:") {
                        n = num.trim().parse().unwrap();
                    }
                }
                let mut raw = vec![0; n];
                if reader.read_exact(&mut raw).is_err() {
                    continue;
                }
                let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
                let reply = response(seen.fetch_add(1, Ordering::SeqCst), &line, body);
                let wire = if let Some(raw_http) = reply.as_str() {
                    raw_http.to_owned()
                } else {
                    let raw = reply.to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                        raw.len()
                    )
                };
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

    fn base(&self) -> String {
        format!("http://{}", self.address)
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

    fn models(&self, config: Value) -> Result<Models> {
        let path = self.temp.path().join("models.json");
        fs::write(&path, config.to_string())?;
        Models::new(&Ledger::open(&self.ledger.root)?, Some(&path))
    }

    fn record(&self, slot: &str, text: &str, privacy: i64) -> Result<String> {
        let id = self.ledger.capture(
            &self.token,
            &json!({"session":"s","source":slot,"role":"user","text":text,"privacy":privacy}),
        )?["id"]
            .as_str()
            .unwrap()
            .to_owned();
        self.ledger.write(|db| {
            propose(
                db,
                &json!({
                    "kind":"episode","slot":slot,"text":text,"materialize":true,
                    "refs":[{"id":id,"start":0,"end":text.chars().count(),"quote":text}]
                }),
            )
        })
    }
}

#[test]
fn desktop_rerank_releases_the_only_reader_and_rechecks_withdrawal() -> Result<()> {
    let book = Book::new()?;
    let revoked = book.record("one", "合成潮汐测试记录甲", 0)?;
    let kept = book.record("two", "合成潮汐测试记录乙", 0)?;
    let source = book.ledger.read(|db| {
        Ok(db.query_row(
            "SELECT evidence FROM refs WHERE memory=?",
            [&revoked],
            |r| r.get::<_, String>(0),
        )?)
    })?;
    book.ledger.enable_pool(1)?;
    let ledger = book.ledger.clone();
    let server = Server::spawn(move |_, _, request| {
        assert_eq!(request["documents"].as_array().unwrap().len(), 2);
        ledger.hide(&source, false).unwrap();
        json!({"results":[{"index":0,"relevance_score":0.9},{"index":1,"relevance_score":0.2}]})
    });
    let models = Models::desktop(&book.ledger)?;
    models.command(
        "configure",
        &json!({
            "mode":"local", "base_url":"", "model":"", "key_env":"",
            "micro":false,"dream":false,"at":"21:00","consent":false,
            "routes":{"rerank":{"mode":"local","base_url":server.url(),"model":"fixture"}}
        }),
    )?;
    let token = book.token.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = tx.send(models.context(&token, &json!({"query":"合成潮汐测试记录"})));
    });
    let packet = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("nested read exhausted the pool")?;
    worker.join().unwrap();
    assert_eq!(server.calls(), 1);
    assert_eq!(packet["memories"].as_array().unwrap().len(), 1);
    assert_eq!(packet["memories"][0]["id"], kept);
    assert!(!packet.to_string().contains(&revoked));
    Ok(())
}

#[test]
fn remote_rerank_requires_request_opt_in_even_with_a_server_grant() -> Result<()> {
    let book = Book::new()?;
    book.record("one", "合成潮汐记录甲", 0)?;
    book.record("two", "合成潮汐记录乙", 0)?;
    let local = Server::spawn(|_, _, _| json!({"results":[]}));
    // Missing synthetic key prevents all network I/O on the remote branch.
    let routes = json!({"rerank":{
        "local":{"base_url":local.url(),"model":"local"},
        "remote":{"base_url":"https://synthetic.invalid/v1","model":"remote",
            "remote":true,"key_env":"EVERNOOK_ABSENT_SYNTHETIC_RERANK_KEY"}
    }});
    let models = book.models(json!({"providers":routes, "remote_tasks":["rerank"]}))?;
    for params in [
        json!({"query":"合成潮汐记录"}),
        json!({"query":"合成潮汐记录","egress":true,"remote_embedding":true}),
        json!({"query":"合成潮汐记录","remote_rerank":false}),
    ] {
        models.context(&book.token, &params)?;
    }
    assert_eq!(local.calls(), 3);
    let explicit = json!({"query":"合成潮汐记录","remote_rerank":true});
    models.context(&book.token, &explicit)?;
    assert_eq!(local.calls(), 3);
    let no_grant = book.models(json!({"providers":routes}))?;
    no_grant.context(&book.token, &explicit)?;
    assert_eq!(local.calls(), 4);
    for params in [
        json!({"query":"合成潮汐记录","egress":false,"remote_rerank":true}),
        json!({"query":"合成潮汐记录","remote_rerank":"true"}),
    ] {
        assert_eq!(
            models.context(&book.token, &params).unwrap_err().0,
            "invalid_remote_rerank"
        );
    }
    assert_eq!(local.calls(), 4);
    Ok(())
}

#[test]
fn model_reranker_reorders_context_and_caps_at_top_20() -> Result<()> {
    let book = Book::new()?;
    let mut ids = Vec::new();
    for i in 0..25 {
        let text = if i == 12 {
            "合成海港航线测试记录：唯一目标灯塔说明".to_owned()
        } else {
            format!("合成海港航线测试记录 第{i}条 普通备忘内容")
        };
        ids.push(book.record(&format!("harbor{i}"), &text, 0)?);
    }

    let seen_counts = Arc::new(Mutex::new(Vec::<usize>::new()));
    let counts_ref = seen_counts.clone();
    let server = Server::spawn(move |_, line, req| {
        assert!(line.starts_with("POST /v1/rerank "));
        let docs = req["documents"].as_array().unwrap();
        counts_ref.lock().unwrap().push(docs.len());
        let results: Vec<Value> = docs
            .iter()
            .enumerate()
            .map(|(i, doc)| {
                let text = doc.as_str().unwrap();
                let score = if text.contains("唯一目标灯塔") {
                    0.99
                } else {
                    0.05 + (i as f64) * 0.001
                };
                json!({"index": i, "relevance_score": score})
            })
            .collect();
        json!({"results": results})
    });

    let models = book.models(json!({
        "providers": {
            "rerank": {
                "local": {
                    "base_url": server.url(),
                    "model": "fixture-rerank",
                    "query_timeout": 1.0
                }
            }
        }
    }))?;

    let packet = models.context(
        &book.token,
        &json!({"query": "合成海港航线测试记录", "budget": 16384}),
    )?;
    let memories = packet["memories"].as_array().unwrap();
    assert!(memories.len() >= 10);
    assert_eq!(memories[0]["id"], ids[12]);
    assert_eq!(server.calls(), 1);
    {
        let counts = seen_counts.lock().unwrap();
        assert!(counts[0] <= 20, "sent {} docs, expected <= 20", counts[0]);
    }

    // Direct top-20 cap verification with 25 synthetic RerankDocs.
    let owned: Vec<(String, String)> = (0..25)
        .map(|i| (format!("id-{i}"), format!("doc number {i}")))
        .collect();
    let docs: Vec<RerankDoc<'_>> = owned
        .iter()
        .map(|(id, text)| RerankDoc {
            id,
            kind: "episode",
            text,
            score: 1.0,
        })
        .collect();
    let reranker = ModelReranker::new(&models, Caller::trusted(false), 0);
    let scores = reranker.rerank("doc", &docs)?.unwrap();
    assert_eq!(scores.len(), 25);
    assert_eq!(*seen_counts.lock().unwrap().last().unwrap(), 20);
    // Tail items (20..25) stay strictly below all reranked top-20 items and strictly descending.
    let min_top = scores[..20].iter().copied().fold(f32::INFINITY, f32::min);
    assert!(scores[20] < min_top);
    assert!(scores[20..].windows(2).all(|w| w[0] > w[1]));
    Ok(())
}

#[test]
fn model_reranker_falls_back_to_rrf_on_timeout_error_or_malformed_reply() -> Result<()> {
    let book = Book::new()?;
    let id_a = book.record("a", "合成星图记录甲", 0)?;
    let id_b = book.record("b", "合成星图记录乙", 0)?;

    // Baseline RRF order without any reranker configured.
    let baseline = Models::new(&book.ledger, None)?;
    let query = json!({"query": "合成星图记录"});
    let expected_order: Vec<String> = baseline.context(&book.token, &query)?["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(expected_order.len(), 2);
    assert!(expected_order.contains(&id_a) && expected_order.contains(&id_b));

    let server = Server::spawn(|call, _, _| {
        match call {
        // 0: exceeds strict query_timeout (0.25s)
        0 => {
            thread::sleep(Duration::from_millis(450));
            json!({"results": []})
        }
        // 1: HTTP 500 error
        1 => Value::String(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail"
                .into(),
        ),
        // 2: malformed JSON reply
        _ => json!({"unexpected": true}),
    }
    });
    let models = book.models(json!({
        "providers": {
            "rerank": {
                "local": {
                    "base_url": server.url(),
                    "model": "fixture-rerank",
                    "query_timeout": 0.25
                }
            }
        }
    }))?;

    for _ in 0..3 {
        let packet = models.context(&book.token, &query)?;
        let got: Vec<String> = packet["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(got, expected_order);
    }
    assert_eq!(server.calls(), 3);
    Ok(())
}

#[test]
fn model_reranker_enforces_privacy_routing_and_auth() -> Result<()> {
    let book = Book::new()?;
    let norm = book.record("norm", "合成山谷笔记 普通版本", 0)?;
    let priv_mem = book.record("priv", "合成山谷笔记 私密首选版本", 1)?;

    // 1. Remote-only rerank route must NEVER be invoked for Private queries (`egress: false`).
    let remote_only = book.models(json!({
        "providers": {
            "rerank": {
                "remote": {
                    "base_url": "https://synthetic.invalid/v1",
                    "model": "remote-rerank",
                    "remote": true,
                    "query_timeout": 0.25
                }
            }
        },
        "remote_tasks": ["rerank"]
    }))?;
    let packet = remote_only.context(
        &book.token,
        &json!({"query": "合成山谷笔记", "egress": false}),
    )?;
    let got: Vec<String> = packet["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(got.contains(&norm) && got.contains(&priv_mem));

    // 2. Local rerank route IS allowed for Private (`egress: false`) and reorders Private first.
    let server = Server::spawn(|_, line, req| {
        assert!(line.starts_with("POST /v1/rerank "));
        let docs = req["documents"].as_array().unwrap();
        let results: Vec<Value> = docs
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let score = if d.as_str().unwrap().contains("私密首选") {
                    0.95
                } else {
                    0.1
                };
                json!({"index": i, "relevance_score": score})
            })
            .collect();
        json!({"results": results})
    });
    let local_models = book.models(json!({
        "providers": {
            "rerank": {
                "local": {
                    "base_url": server.url(),
                    "model": "local-rerank",
                    "query_timeout": 1.0
                }
            }
        }
    }))?;
    let packet = local_models.context(
        &book.token,
        &json!({"query": "合成山谷笔记", "egress": false}),
    )?;
    assert_eq!(packet["memories"][0]["id"], priv_mem);
    assert_eq!(server.calls(), 1);

    // 3. Secret tier returns Ok(None) with zero network calls; bad token surfaces permission_denied.
    let docs = [
        RerankDoc {
            id: "1",
            kind: "episode",
            text: "a",
            score: 1.0,
        },
        RerankDoc {
            id: "2",
            kind: "episode",
            text: "b",
            score: 0.5,
        },
    ];
    let secret = ModelReranker::new(&local_models, Caller::trusted(false), 2);
    assert_eq!(secret.rerank("q", &docs)?, None);
    // Unknown and malformed tokens (`""`, `>128B`, `\0`) all surface `permission_denied`.
    let oversized = "x".repeat(200);
    for bad in ["invalid-token", "", oversized.as_str(), "bad\0token"] {
        let bad_auth = ModelReranker::new(&local_models, Caller::token(bad), 0);
        assert_eq!(
            bad_auth.rerank("q", &docs).unwrap_err().0,
            "permission_denied",
            "token {bad:?}"
        );
    }
    assert_eq!(server.calls(), 1);
    Ok(())
}

#[test]
fn graph_rebuild_uses_only_normal_loopback_and_rechecks_before_schema_fallback() -> Result<()> {
    let book = Book::new()?;
    let keep = book.record("keep", "星溪小组邀请了南岚。", 0)?;
    book.record("private", "私密标记月桥。", 1)?;
    let withdrawn = book.record("withdraw", "雨舟记录需要撤回。", 0)?;
    let source: String = book.ledger.read(|db| {
        Ok(db.query_row(
            "SELECT evidence FROM refs WHERE memory=?",
            [&withdrawn],
            |r| r.get(0),
        )?)
    })?;
    let ledger = book.ledger.clone();
    let server = Server::spawn(move |_, _, request| {
        let input = request["messages"][1]["content"].as_str().unwrap();
        assert!(!input.contains("月桥"));
        if input.contains("雨舟") {
            ledger.hide(&source, false).unwrap();
            return Value::String("HTTP/1.1 400 Bad Request\r\nContent-Length: 11\r\nConnection: close\r\n\r\nunsupported".into());
        }
        assert!(input.contains("南岚"));
        let reply = json!({"entities":[{"surface":"南岚","canonical":"南岚","kind":"person"},
            {"surface":"无此人物","canonical":"无此人物","kind":"person"}], "edges":[]});
        json!({"choices":[{"message":{"content":reply.to_string()}}]})
    });
    let models = book.models(json!({"providers":{"dream":{"local":{
        "base_url":server.url(), "model":"fixture", "retries":1
    }}}}))?;
    let extractor = models.entity_extractor(0)?;
    assert!(
        evernook_memory::EntityExtractor::extract(&extractor, "无分层文本", "episode", "a")
            .is_err()
    );
    assert_eq!(server.calls(), 0);
    models.rebuild_graph_local()?;
    assert_eq!(server.calls(), 2);
    book.ledger.read(|db| {
        let ids = db.prepare("SELECT em.memory FROM entity_mentions em JOIN entities e ON e.id=em.entity WHERE e.kind='person' AND e.canonical IN ('南岚','无此人物')")?
            .query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(ids, vec![keep]);
        Ok(())
    })?;
    assert_eq!(
        Models::new(&book.ledger, None)?
            .rebuild_graph_local()
            .unwrap_err()
            .0,
        "local_model_unavailable"
    );
    Ok(())
}

#[test]
fn model_entity_extractor_validates_verbatim_spans_supports_schema_fallback_and_ollama()
-> Result<()> {
    let book = Book::new()?;
    let body = "林青负责「极光计划」，仓库代号 AUR-91，目前部署在成都节点。";

    // OpenAI endpoint: first call rejects `response_format` with HTTP 400 -> automatic fallback succeeds.
    let server = Server::spawn(|call, line, req| {
        assert!(line.starts_with("POST /v1/chat/completions "));
        if call == 0 {
            assert_eq!(req["response_format"]["type"], "json_schema");
            return Value::String(
                "HTTP/1.1 400 Bad Request\r\nContent-Length: 11\r\nConnection: close\r\n\r\nunsupported"
                    .into(),
            );
        }
        assert!(
            req.get("response_format").is_none() || req["response_format"]["type"] != "json_schema"
        );
        let reply = json!({
            "entities": [
                {"surface": "林青", "canonical": "林青", "kind": "person", "start": 0, "end": 2},
                {"surface": "极光计划", "canonical": "极光计划", "kind": "project", "aliases": ["AUR-91", "虚构别名"]},
                {"surface": "AUR-91", "canonical": "AUR-91", "kind": "code"},
                {"surface": "成都节点", "canonical": "成都节点", "kind": "place"},
                {"surface": "虚构人物", "canonical": "虚构人物", "kind": "person"}
            ],
            "edges": [
                {"src": "林青", "predicate": "负责", "dst": "极光计划", "quote": "林青负责「极光计划」"},
                {"src": "AUR-91", "predicate": "部署在", "dst": "成都节点", "quote": "仓库代号 AUR-91，目前部署在成都节点"},
                {"src": "林青", "predicate": "认识", "dst": "虚构人物", "quote": "林青负责「极光计划」"},
                {"src": "林青", "predicate": "驻扎", "dst": "成都节点", "quote": "林青住在成都节点"}
            ]
        });
        json!({"choices": [{"message": {"content": format!("<think>reasoning</think>\n```json\n{reply}\n```")}}]})
    });

    let models = book.models(json!({
        "providers": {
            "dream": {
                "local": {
                    "protocol": "openai",
                    "base_url": server.url(),
                    "model": "fixture-dream",
                    "retries": 0
                }
            }
        }
    }))?;
    let extractor = models.entity_extractor(0)?;
    assert!(extractor.is_enabled());
    let got = extractor.extract_checked(body, "fact", "project.aurora")?;
    assert_eq!(server.calls(), 2); // schema attempt + plain fallback
    assert_eq!(got.entities.len(), 4);
    assert_eq!(got.edges.len(), 2);

    // Every surviving entity span is verbatim in `body` by Unicode scalar offset.
    let chars: Vec<char> = body.chars().collect();
    for ent in &got.entities {
        let verbatim: String = chars[ent.start..ent.end].iter().collect();
        assert_eq!(verbatim, ent.surface);
    }
    assert_eq!(got.entities[1].aliases, vec!["AUR-91"]);
    assert_eq!(got.edges[0].src_canonical, "林青");
    assert_eq!(got.edges[0].predicate, "负责");
    assert_eq!(got.edges[0].dst_canonical, "极光计划");
    assert_eq!(got.edges[1].src_canonical, "AUR-91");
    assert_eq!(got.edges[1].dst_canonical, "成都节点");

    // Native Ollama protocol (`/api/chat`) works end-to-end too (falling back to `micro` when `dream` absent).
    let ollama_server = Server::spawn(|_, line, req| {
        assert!(line.starts_with("POST /api/chat "));
        assert!(req["format"].is_object());
        let content = json!({
            "entities": [
                {"surface": "林青", "canonical": "林青", "kind": "person"},
                {"surface": "极光计划", "canonical": "极光计划", "kind": "project"}
            ],
            "edges": [
                {"src": "林青", "predicate": "负责", "dst": "极光计划", "quote": "林青负责「极光计划」"}
            ]
        })
        .to_string();
        json!({"message": {"content": content}, "done_reason": "stop"})
    });
    let ollama_models = book.models(json!({
        "providers": {
            "micro": {
                "local": {
                    "protocol": "ollama",
                    "base_url": ollama_server.base(),
                    "model": "qwen2.5:7b",
                    "retries": 0
                }
            }
        }
    }))?;
    let ollama_ext = ollama_models.entity_extractor(1)?;
    assert!(ollama_ext.is_enabled());
    let got_ollama = ollama_ext.extract(body, "episode", "private.slot")?;
    assert_eq!(got_ollama.entities.len(), 2);
    assert_eq!(got_ollama.edges.len(), 1);
    assert_eq!(ollama_server.calls(), 1);
    Ok(())
}

#[test]
fn model_entity_extractor_enforces_privacy_secret_revocation_and_error_fallback() -> Result<()> {
    let book = Book::new()?;
    let server = Server::spawn(|_, _, _| {
        Value::String(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom"
                .into(),
        )
    });

    // 1. Secret (privacy=2) never dispatches even when local dream/micro is configured.
    let local_models = book.models(json!({
        "providers": {
            "dream": {
                "local": {
                    "base_url": server.url(),
                    "model": "fixture-dream",
                    "retries": 0
                }
            }
        }
    }))?;
    let secret_ext = local_models.entity_extractor(2)?;
    assert!(!secret_ext.is_enabled());
    assert_eq!(
        secret_ext.extract_checked("Secret token body", "fact", "s")?,
        Extraction::default()
    );
    assert_eq!(server.calls(), 0);

    // 2. Graceful fallback on HTTP 500 in `extract()` vs explicit error in `extract_checked()`.
    let normal_ext = local_models.entity_extractor(0)?;
    assert_eq!(
        normal_ext.extract("Alice manages Project Orion.", "fact", "p")?,
        Extraction::default()
    );
    assert!(
        normal_ext
            .extract_checked("Alice manages Project Orion.", "fact", "p")
            .is_err()
    );
    assert_eq!(server.calls(), 2);

    // 3. Revocation immediately stops extraction with zero further calls.
    local_models.revoke();
    assert!(!normal_ext.is_enabled());
    assert_eq!(
        normal_ext.extract_checked("Alice manages Project Orion.", "fact", "p")?,
        Extraction::default()
    );
    assert_eq!(server.calls(), 2);

    // 4. Remote-only dream route must NEVER be enabled for Private (privacy=1).
    let remote_models = book.models(json!({
        "providers": {
            "dream": {
                "remote": {
                    "base_url": "https://synthetic.invalid/v1",
                    "model": "remote-dream",
                    "remote": true
                }
            }
        },
        "remote_tasks": ["dream"]
    }))?;
    let priv_ext = remote_models.entity_extractor(1)?;
    assert!(!priv_ext.is_enabled());
    assert_eq!(
        priv_ext.extract_checked("Private Alice note", "fact", "priv")?,
        Extraction::default()
    );
    // Per-row `extract_for` refuses cross-tier calls (prevents feeding Private rows to a Normal extractor).
    let norm_remote = remote_models.entity_extractor(0)?;
    assert_eq!(
        norm_remote
            .extract_for_checked(1, "Private Alice note", "fact", "priv")
            .unwrap_err()
            .0,
        "privacy_mismatch"
    );
    assert_eq!(
        norm_remote.extract_for(1, "Private Alice note", "fact", "priv")?,
        Extraction::default()
    );
    // Unknown/untrusted `kind` values are rejected before reaching any remote payload.
    assert_eq!(
        norm_remote
            .extract_checked("Alice note", "password: secret", "s")
            .unwrap_err()
            .0,
        "invalid_arguments"
    );
    // Stateless per-row helper respects Private->local-only and Secret->never.
    assert_eq!(
        remote_models.extract_entities(1, "Private Alice note", "fact", "priv")?,
        Extraction::default()
    );
    assert_eq!(
        remote_models.extract_entities(2, "Secret Alice note", "fact", "sec")?,
        Extraction::default()
    );
    Ok(())
}

#[test]
fn model_reranker_handles_20_by_7kib_docs_and_64_large_docs_within_budget() -> Result<()> {
    let book = Book::new()?;
    let seen_lens = Arc::new(Mutex::new(Vec::<usize>::new()));
    let lens_ref = seen_lens.clone();
    let server = Server::spawn(move |_, line, req| {
        assert!(line.starts_with("POST /v1/rerank "));
        let docs = req["documents"].as_array().unwrap();
        lens_ref.lock().unwrap().push(docs.len());
        let results: Vec<Value> = docs
            .iter()
            .enumerate()
            .map(|(i, _)| json!({"index": i, "relevance_score": (docs.len() - i) as f64 * 0.01}))
            .collect();
        json!({"results": results})
    });
    let models = book.models(json!({
        "providers": {
            "rerank": {
                "local": {
                    "base_url": server.url(),
                    "model": "fixture-rerank",
                    "query_timeout": 2.0
                }
            }
        }
    }))?;

    // 1. 20 × 7 KiB docs (~140 KiB total > old 128 KiB EMBED_INPUT) must succeed without dropping rerank.
    let owned_20: Vec<(String, String)> = (0..20)
        .map(|i| {
            (
                format!("id-{i}"),
                format!("doc-{i}: {}", "x".repeat(7 * 1024)),
            )
        })
        .collect();
    let docs_20: Vec<RerankDoc<'_>> = owned_20
        .iter()
        .map(|(id, text)| RerankDoc {
            id,
            kind: "episode",
            text,
            score: 1.0,
        })
        .collect();
    let reranker = ModelReranker::new(&models, Caller::trusted(false), 0);
    let scores_20 = reranker
        .rerank("large batch query", &docs_20)?
        .expect("20x7KiB rerank must not hit model_input_too_large");
    assert_eq!(scores_20.len(), 20);
    assert!(scores_20[0] > scores_20[19]);

    // 2. 64 × 8 KiB docs with `with_top_k(64)` also fits strictly under RERANK_INPUT via adaptive truncation.
    let owned_64: Vec<(String, String)> = (0..64)
        .map(|i| (format!("big-{i}"), format!("b-{i}: {}", "y".repeat(8192))))
        .collect();
    let docs_64: Vec<RerankDoc<'_>> = owned_64
        .iter()
        .map(|(id, text)| RerankDoc {
            id,
            kind: "episode",
            text,
            score: 1.0,
        })
        .collect();
    let reranker_64 = ModelReranker::new(&models, Caller::trusted(false), 0).with_top_k(64);
    let scores_64 = reranker_64
        .rerank("max top_k query", &docs_64)?
        .expect("64x8KiB rerank must adaptively stay under RERANK_INPUT");
    assert_eq!(scores_64.len(), 64);
    assert_eq!(*seen_lens.lock().unwrap(), vec![20, 64]);
    assert_eq!(server.calls(), 2);
    Ok(())
}

#[test]
fn rebuild_graph_local_degrades_malformed_and_truncated_replies_without_aborting_batch()
-> Result<()> {
    let book = Book::new()?;
    let row1 = book.record("r1", "林岚加入了星舟团队。", 0)?;
    let _row2 = book.record("r2", "第二条触发畸形回复的记录。", 0)?;
    let _row3_trunc = book.record("r3", "第三条触发截断回复的记录。", 0)?;
    let row4 = book.record("r4", "青禾负责灯塔计划。", 0)?;

    let server = Server::spawn(|_, _, req| {
        let input = req["messages"][1]["content"].as_str().unwrap();
        if input.contains("林岚") {
            let reply = json!({
                "entities": [{"surface": "林岚", "canonical": "林岚", "kind": "person"}],
                "edges": []
            });
            json!({"choices": [{"message": {"content": reply.to_string()}}]})
        } else if input.contains("畸形回复") {
            json!({"choices": [{"message": {"content": "not valid json {{{"}}]})
        } else if input.contains("截断回复") {
            json!({"choices": [{"finish_reason": "length", "message": {"content": "{\"entities\":["}}]})
        } else {
            assert!(input.contains("青禾"));
            let reply = json!({
                "entities": [{"surface": "青禾", "canonical": "青禾", "kind": "person"}],
                "edges": []
            });
            json!({"choices": [{"message": {"content": reply.to_string()}}]})
        }
    });

    let models = book.models(json!({
        "providers": {
            "dream": {
                "local": {
                    "base_url": server.url(),
                    "model": "fixture",
                    "retries": 0
                }
            }
        }
    }))?;

    models.rebuild_graph_local()?;
    assert_eq!(server.calls(), 4);
    let committed: Vec<(String, String)> = book.ledger.read(|db| {
        let mut stmt = db.prepare(
            "SELECT e.canonical, em.memory FROM entity_mentions em
             JOIN entities e ON e.id = em.entity
             WHERE e.kind = 'person' AND e.canonical IN ('林岚', '青禾')
             ORDER BY e.canonical",
        )?;
        Ok(stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    assert_eq!(
        committed,
        vec![("林岚".into(), row1), ("青禾".into(), row4)]
    );
    Ok(())
}
