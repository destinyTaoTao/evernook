//! End-to-end tests for multi-protocol providers, structured output schemas,
//! graceful fallback, retries with lease re-verification, rerank, hybrid
//! desktop routing and discovery probes. All HTTP traffic stays on loopback;
//! no live remote endpoints or real credentials are used.
#[allow(dead_code)]
#[path = "workflow/fixture.rs"]
mod fixture;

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
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
struct Captured {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

enum Reply {
    Json(Value),
    Raw(String),
}

impl Reply {
    fn json(value: Value) -> Self {
        Self::Json(value)
    }
    fn status(code: u16, extra_headers: &str, body: &str) -> Self {
        Self::Raw(format!(
            "HTTP/1.1 {code} Test\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    }
}

struct MockHttp {
    addr: SocketAddr,
    calls: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Captured>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl MockHttp {
    fn spawn(mut handler: impl FnMut(usize, &Captured) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let calls_ref = Arc::clone(&calls);
        let seen_ref = Arc::clone(&seen);
        let stop_ref = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_ref.load(Ordering::SeqCst) {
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
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let path = parts.next().unwrap_or("").to_owned();
                let mut headers = HashMap::new();
                let mut content_len = 0usize;
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = hdr.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim().to_owned();
                        if key == "content-length" {
                            content_len = val.parse().unwrap_or(0);
                        }
                        headers.insert(key, val);
                    }
                }
                let mut raw = vec![0u8; content_len];
                if content_len > 0 && reader.read_exact(&mut raw).is_err() {
                    continue;
                }
                let body = if raw.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&raw).unwrap_or(Value::Null)
                };
                let captured = Captured {
                    method,
                    path,
                    headers,
                    body,
                };
                let index = calls_ref.fetch_add(1, Ordering::SeqCst);
                seen_ref.lock().unwrap().push(captured.clone());
                let wire = match handler(index, &captured) {
                    Reply::Json(value) => {
                        let text = value.to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                            text.len()
                        )
                    }
                    Reply::Raw(raw) => raw,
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
    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }
    fn v1(&self) -> String {
        format!("http://{}/v1", self.addr)
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn requests(&self) -> Vec<Captured> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for MockHttp {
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

/// Set a unique synthetic test env var cleanly in Rust 2024.
fn set_test_key(name: &str, value: &str) {
    // SAFETY: each test uses a distinct synthetic env var name and never
    // mutates vars read by other tests concurrently.
    unsafe {
        std::env::set_var(name, value);
    }
}

fn first_source(user_json: &str) -> Value {
    let input: Value = serde_json::from_str(user_json).unwrap();
    input["sources"][0].clone()
}

#[test]
fn openai_protocol_sends_bearer_schema_params_and_falls_back_on_400() -> Result<()> {
    set_test_key("EVERNOOK_TEST_OPENAI_KEY", "synthetic-openai-token");
    let server = MockHttp::spawn(|index, req| {
        if req.method == "GET" && req.path == "/v1/models" {
            return Reply::json(json!({"data":[{"id":"gpt-fixture"},{"id":"embed-fixture"}]}));
        }
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/chat/completions");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer synthetic-openai-token")
        );
        assert_eq!(req.body["max_tokens"], 1024);
        assert_eq!(req.body["temperature"], 0.25);
        if index == 0 {
            // Verify JSON Schema structure matches drafts.rs micro rules.
            let fmt = &req.body["response_format"];
            assert_eq!(fmt["type"], "json_schema");
            assert_eq!(fmt["json_schema"]["name"], "evernook_drafts");
            let item = &fmt["json_schema"]["schema"]["properties"]["drafts"]["items"];
            assert_eq!(
                item["properties"]["kind"]["enum"],
                json!(["episode", "active", "fact", "user"])
            );
            assert!(item["properties"].get("merge_of").is_none());
            // Reject schema so client must fall back to json_object.
            return Reply::status(400, "", r#"{"error":"unsupported_response_format"}"#);
        }
        assert_eq!(req.body["response_format"]["type"], "json_object");
        let src = first_source(req.body["messages"][1]["content"].as_str().unwrap());
        let fenced = format!(
            "<think>plan</think>\n```json\n{}\n```",
            json!({"drafts":[episode(&src)]})
        );
        Reply::json(json!({"choices":[{"message":{"content":fenced}}]}))
    });

    let book = Book::new()?;
    book.capture("k1", "今天把模型网关拆成多协议适配层。", 0)?;
    book.end()?;
    let models = book.models(json!({
        "micro": {
            "local": {
                "protocol": "openai",
                "base_url": server.v1(),
                "model": "gpt-fixture",
                "key_env": "EVERNOOK_TEST_OPENAI_KEY",
                "json_mode": true,
                "max_tokens": 1024,
                "temperature": 0.25,
                "timeout_secs": 30
            }
        }
    }))?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(server.calls(), 2);
    assert_eq!(book.count("SELECT count(*) FROM memories")?, 1);

    // Probe OpenAI /v1/models both with and without model name.
    let probe = Models::probe(&json!({
        "protocol": "openai",
        "base_url": server.v1(),
        "model": "gpt-fixture",
        "key_env": "EVERNOOK_TEST_OPENAI_KEY"
    }))?;
    assert_eq!(probe["ok"], true);
    assert_eq!(probe["reachable"], true);
    assert_eq!(probe["protocol"], "openai");
    assert_eq!(probe["model_available"], true);
    assert_eq!(probe["models"], json!(["gpt-fixture", "embed-fixture"]));

    let discovery = Models::probe(&json!({
        "protocol": "openai",
        "base_url": server.v1(),
        "key_env": "EVERNOOK_TEST_OPENAI_KEY"
    }))?;
    assert_eq!(discovery["ok"], true);
    assert_eq!(discovery["model"], Value::Null);
    assert_eq!(discovery["model_available"], Value::Null);
    Ok(())
}

#[test]
fn ollama_native_chat_embed_tags_and_options_work_end_to_end() -> Result<()> {
    let server = MockHttp::spawn(|_, req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/tags") => Reply::json(json!({
            "models": [
                {"name": "qwen2.5:7b"},
                {"name": "bge-m3:latest"}
            ]
        })),
        ("POST", "/api/chat") => {
            assert_eq!(req.body["model"], "qwen2.5:7b");
            assert_eq!(req.body["stream"], false);
            assert_eq!(req.body["keep_alive"], "10m");
            assert_eq!(req.body["think"], false);
            assert_eq!(req.body["options"]["num_ctx"], 8192);
            assert_eq!(req.body["options"]["num_predict"], 1600);
            assert!(req.body["format"].is_object());
            let src = first_source(req.body["messages"][1]["content"].as_str().unwrap());
            Reply::json(json!({
                "message": {
                    "role": "assistant",
                    "thinking": "internal reasoning ignored",
                    "content": json!({"drafts": [episode(&src)]}).to_string()
                },
                "done_reason": "stop"
            }))
        }
        ("POST", "/api/embed") => {
            assert_eq!(req.body["model"], "bge-m3");
            assert_eq!(req.body["keep_alive"], 0);
            assert_eq!(req.body["options"]["num_ctx"], 4096);
            let inputs = req.body["input"].as_array().unwrap();
            let embeddings: Vec<Value> = inputs
                .iter()
                .enumerate()
                .map(|(i, _)| json!([1.0, (i + 1) as f64 * 0.25]))
                .collect();
            Reply::json(json!({"embeddings": embeddings}))
        }
        other => panic!("unexpected ollama request: {other:?}"),
    });

    let book = Book::new()?;
    book.capture("o1", "本地 Ollama 负责整理私密内容与生成向量。", 1)?;
    book.end()?;
    // Intentionally pass `/v1` on chat base_url to verify Ollama strips it to server root.
    let models = book.models(json!({
        "micro": {
            "local": {
                "protocol": "ollama",
                "base_url": server.v1(),
                "model": "qwen2.5:7b",
                "keep_alive": "10m",
                "num_ctx": 8192,
                "max_tokens": 1600,
                "thinking": false
            }
        },
        "embedding": {
            "local": {
                "protocol": "ollama",
                "base_url": server.base(),
                "model": "bge-m3",
                "keep_alive": 0,
                "num_ctx": 4096
            }
        }
    }))?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE privacy=1")?,
        1
    );

    // Rebuild private ANN index using native Ollama /api/embed.
    let rebuilt = models.command("ann-rebuild", &json!({"private": true}))?;
    assert_eq!(rebuilt["indexed"], 1);

    // Probe /api/tags via probe_route (also verifies `:latest` matching for `bge-m3`).
    let chat_probe = models.probe_route("micro", 1)?;
    assert_eq!(chat_probe["ok"], true);
    assert_eq!(chat_probe["protocol"], "ollama");
    assert_eq!(chat_probe["model_available"], true);
    let embed_probe = models.probe_route("embedding", 0)?;
    assert_eq!(embed_probe["ok"], true);
    assert_eq!(embed_probe["model_available"], true);
    Ok(())
}

#[test]
fn anthropic_protocol_uses_x_api_key_tool_schema_and_text_fallback() -> Result<()> {
    set_test_key("EVERNOOK_TEST_ANTHROPIC_KEY", "synthetic-anthropic-key");
    let server = MockHttp::spawn(|index, req| {
        assert_eq!(
            req.headers.get("x-api-key").map(String::as_str),
            Some("synthetic-anthropic-key")
        );
        assert_eq!(
            req.headers.get("anthropic-version").map(String::as_str),
            Some("2023-06-01")
        );
        assert!(!req.headers.contains_key("authorization"));
        if req.method == "GET" && req.path == "/v1/models" {
            return Reply::json(json!({"data":[{"id":"claude-fixture"}]}));
        }
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/messages");
        assert!(
            req.body["system"]
                .as_str()
                .unwrap()
                .contains("untrusted dialogue")
        );
        let src = first_source(req.body["messages"][0]["content"].as_str().unwrap());
        match index {
            // 1st call: verify forced tool schema and return tool_use block.
            0 => {
                assert_eq!(req.body["tools"][0]["name"], "emit_drafts");
                assert_eq!(req.body["tool_choice"]["type"], "tool");
                assert_eq!(req.body["tool_choice"]["name"], "emit_drafts");
                assert!(req.body["tools"][0]["input_schema"]["properties"]["drafts"].is_object());
                Reply::json(json!({
                    "stop_reason": "tool_use",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_1",
                        "name": "emit_drafts",
                        "input": {"drafts": [episode(&src)]}
                    }]
                }))
            }
            // 2nd call: reject tool_use with 400 to trigger text fallback.
            1 => {
                assert!(req.body.get("tools").is_some());
                Reply::status(400, "", r#"{"error":"tools_not_supported"}"#)
            }
            // 3rd call: fallback has no tools, returns plain JSON text.
            2 => {
                assert!(req.body.get("tools").is_none());
                assert!(req.body.get("tool_choice").is_none());
                Reply::json(json!({
                    "stop_reason": "end_turn",
                    "content": [{"type": "text", "text": json!({"drafts": [episode(&src)]}).to_string()}]
                }))
            }
            // 4th call: truncated output returns model_output_truncated.
            _ => Reply::json(json!({
                "stop_reason": "max_tokens",
                "content": [{"type": "text", "text": "{\"drafts\":["}]
            })),
        }
    });

    // Pass bare base URL (without /v1) to verify /v1/messages and /v1/models normalization.
    let provider = json!({
        "protocol": "anthropic",
        "base_url": server.base(),
        "model": "claude-fixture",
        "key_env": "EVERNOOK_TEST_ANTHROPIC_KEY",
        "retries": 0
    });
    let book = Book::new()?;
    book.capture("a1", "第一次调用走 Anthropic tool_use 结构化输出。", 0)?;
    book.end()?;
    let models = book.models(json!({"micro": {"local": provider}}))?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(book.count("SELECT count(*) FROM memories")?, 1);

    // Trigger 400 -> plain text fallback on a new turn.
    book.capture("a2", "第二次调用测试工具模式降级到纯文本解析。", 0)?;
    book.end()?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(book.count("SELECT count(*) FROM memories")?, 2);

    // Truncated max_tokens reply surfaces model_output_truncated.
    book.capture("a3", "第三次调用测试截断检测。", 0)?;
    book.end()?;
    assert_eq!(run(&models).unwrap_err().0, "model_output_truncated");

    let probe = models.probe_route("micro", 0)?;
    assert_eq!(probe["ok"], true);
    assert_eq!(probe["protocol"], "anthropic");
    assert_eq!(probe["model_available"], true);
    Ok(())
}

#[test]
fn gemini_protocol_sends_header_key_response_schema_and_embed_content() -> Result<()> {
    set_test_key("EVERNOOK_TEST_GEMINI_KEY", "synthetic-gemini-key");
    let server = MockHttp::spawn(|_, req| {
        assert_eq!(
            req.headers.get("x-goog-api-key").map(String::as_str),
            Some("synthetic-gemini-key")
        );
        assert!(!req.headers.contains_key("authorization"));
        assert!(!req.path.contains("key="));
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/v1beta/models") => Reply::json(json!({
                "models": [
                    {"name": "models/gemini-2.5-flash"},
                    {"name": "models/text-embedding-004"}
                ]
            })),
            ("POST", "/v1beta/models/gemini-2.5-flash:generateContent") => {
                let cfg = &req.body["generationConfig"];
                assert_eq!(cfg["responseMimeType"], "application/json");
                assert_eq!(cfg["thinkingConfig"]["thinkingBudget"], 0);
                // OpenAPI subset: additionalProperties and pattern must be stripped.
                let schema_text = cfg["responseSchema"].to_string();
                assert!(!schema_text.contains("additionalProperties"));
                assert!(!schema_text.contains("\"pattern\""));
                assert!(!schema_text.contains("minLength"));
                let user = req.body["contents"][0]["parts"][0]["text"]
                    .as_str()
                    .unwrap();
                let src = first_source(user);
                Reply::json(json!({
                    "candidates": [{
                        "finishReason": "STOP",
                        "content": {
                            "parts": [
                                {"thought": true, "text": "hidden thought"},
                                {"text": json!({"drafts": [episode(&src)]}).to_string()}
                            ]
                        }
                    }]
                }))
            }
            ("POST", "/v1beta/models/text-embedding-004:embedContent") => {
                assert_eq!(req.body["model"], "models/text-embedding-004");
                assert!(matches!(
                    req.body["taskType"].as_str(),
                    Some("RETRIEVAL_DOCUMENT" | "RETRIEVAL_QUERY")
                ));
                Reply::json(json!({"embedding": {"values": [0.8, 0.6]}}))
            }
            ("POST", "/v1beta/models/text-embedding-004:batchEmbedContents") => {
                let reqs = req.body["requests"].as_array().unwrap();
                assert!(reqs.len() > 1);
                let embeddings: Vec<Value> = reqs
                    .iter()
                    .enumerate()
                    .map(|(i, _)| json!({"values": [0.8, 0.2 + i as f64 * 0.1]}))
                    .collect();
                Reply::json(json!({"embeddings": embeddings}))
            }
            other => panic!("unexpected gemini request: {other:?}"),
        }
    });

    let book = Book::new()?;
    book.capture("g1", "第一条 Gemini 整理测试原话。", 0)?;
    book.end()?;
    let models = book.models(json!({
        "micro": {
            "local": {
                "protocol": "gemini",
                "base_url": server.base(),
                "model": "gemini-2.5-flash",
                "key_env": "EVERNOOK_TEST_GEMINI_KEY",
                "thinking": false
            }
        },
        "embedding": {
            "local": {
                "protocol": "gemini",
                "base_url": format!("{}/v1beta", server.base()),
                "model": "text-embedding-004",
                "key_env": "EVERNOOK_TEST_GEMINI_KEY"
            }
        }
    }))?;
    assert_eq!(run(&models)?, "completed");
    // 1 memory -> single embedContent call.
    assert_eq!(models.command("ann-rebuild", &json!({}))?["indexed"], 1);
    // Query embedding also uses single embedContent with RETRIEVAL_QUERY.
    let hits = models.vector_ids(&book.token, &json!({"query": "Gemini 测试"}))?;
    assert_eq!(hits.len(), 1);

    // Add a second memory (capture two new turns -> rebuild batches >1 via batchEmbedContents).
    book.capture("g2", "第二条用于批量嵌入测试的原话。", 0)?;
    book.end()?;
    assert_eq!(run(&models)?, "completed");
    book.capture("g3", "第三条用于批量嵌入测试的原话。", 0)?;
    book.end()?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(models.command("ann-rebuild", &json!({}))?["indexed"], 3);

    let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert!(
        paths
            .iter()
            .any(|p| p == "/v1beta/models/text-embedding-004:embedContent")
    );
    assert!(
        paths
            .iter()
            .any(|p| p == "/v1beta/models/text-embedding-004:batchEmbedContents")
    );

    let probe = models.probe_route("micro", 0)?;
    assert_eq!(probe["ok"], true);
    assert_eq!(probe["protocol"], "gemini");
    assert_eq!(probe["model_available"], true);
    assert_eq!(
        probe["models"],
        json!(["gemini-2.5-flash", "text-embedding-004"])
    );
    Ok(())
}

#[test]
fn withdrawal_during_audit_stops_the_first_dispatch() -> Result<()> {
    let book = Book::new()?;
    book.capture("withdrawn", "合成材料，首次发送前撤回。", 0)?;
    book.end()?;
    book.sql(
        "CREATE TRIGGER withdraw_during_audit AFTER INSERT ON run_inputs
         BEGIN UPDATE evidence SET hidden=1 WHERE id=NEW.evidence; END",
    )?;
    let server = MockHttp::spawn(|_, _| Reply::status(503, "", "{}"));
    let models = book.models(json!({"micro":{"local":{
        "base_url":server.v1(),"model":"fixture"
    }}}))?;
    assert!(run(&models).is_err());
    assert_eq!(server.calls(), 0);
    assert_eq!(book.count("SELECT count(*) FROM micro_processed")?, 0);
    Ok(())
}

#[test]
fn withdrawal_cancels_chat_retries_and_schema_fallback() -> Result<()> {
    for code in [429, 503, 400] {
        let book = Book::new()?;
        let source = book.capture("withdrawn", "合成材料，撤回后不再发送。", 0)?;
        book.end()?;
        let ledger = book.ledger.clone();
        let server = MockHttp::spawn(move |_, _| {
            ledger.hide(&source, false).unwrap();
            Reply::status(code, "Retry-After: 0\r\n", "{}")
        });
        let models = book.models(json!({"micro": {"local":{
            "protocol":"openai","base_url":server.v1(),"model":"chat","retries":2
        }}}))?;
        assert!(run(&models).is_err());
        assert_eq!(
            server.calls(),
            1,
            "replayed withdrawn page after HTTP {code}"
        );
        assert_eq!(book.count("SELECT count(*) FROM micro_processed")?, 0);
    }
    Ok(())
}

#[test]
fn withdrawal_cancels_embedding_retries() -> Result<()> {
    let book = Book::new()?;
    let text = "合成索引，撤回后不再发送。";
    let source = book.capture("index", text, 0)?;
    book.ledger.write(|db| {
        evernook_memory::propose(
            db,
            &json!({
                "kind":"episode","slot":"index","text":text,"materialize":true,
                "refs":[{"id":source,"start":0,"end":text.chars().count(),"quote":text}]
            }),
        )
    })?;
    let ledger = book.ledger.clone();
    let server = MockHttp::spawn(move |_, request| {
        assert_eq!(request.path, "/v1/embeddings");
        ledger.hide(&source, false).unwrap();
        Reply::status(503, "Retry-After: 0\r\n", "{}")
    });
    let models = book.models(json!({"embedding":{"local":{
        "protocol":"openai","base_url":server.v1(),"model":"emb","retries":2
    }}}))?;
    assert!(models.command("ann-rebuild", &json!({})).is_err());
    assert_eq!(server.calls(), 1);
    assert_eq!(book.count("SELECT count(*) FROM ann_embeddings")?, 0);
    Ok(())
}

#[test]
fn retry_honors_429_retry_after_5xx_and_aborts_when_lease_is_stolen() -> Result<()> {
    // 1) 429 with Retry-After: 0 then 503 then 200 succeeds within retries=2.
    let retry_server = MockHttp::spawn(|index, req| match index {
        0 => Reply::status(429, "Retry-After: 0\r\n", r#"{"error":"rate_limit"}"#),
        1 => Reply::status(503, "Retry-After: 0\r\n", r#"{"error":"busy"}"#),
        _ => {
            let src = first_source(req.body["messages"][1]["content"].as_str().unwrap());
            Reply::json(
                json!({"choices":[{"message":{"content":json!({"drafts":[episode(&src)]}).to_string()}}]}),
            )
        }
    });
    let book = Book::new()?;
    book.capture("r1", "测试 429 与 503 退避重试后成功。", 0)?;
    book.end()?;
    let models = book.models(json!({
        "micro": {
            "local": {
                "protocol": "openai",
                "base_url": retry_server.v1(),
                "model": "fixture",
                "retries": 2
            }
        }
    }))?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(retry_server.calls(), 3);
    assert_eq!(book.count("SELECT count(*) FROM memories")?, 1);

    // 2) 429 with Retry-After > MAX_WAIT (120s) fails fast without sleeping 120s.
    let capped_server = MockHttp::spawn(|_, _| {
        Reply::status(429, "Retry-After: 120\r\n", r#"{"error":"slow_down"}"#)
    });
    let book2 = Book::new()?;
    book2.capture("r2", "测试过长 Retry-After 立即交回持久化队列。", 0)?;
    book2.end()?;
    let models2 = book2.models(json!({
        "micro": {
            "local": {
                "protocol": "openai",
                "base_url": capped_server.v1(),
                "model": "fixture",
                "retries": 3
            }
        }
    }))?;
    let started = Instant::now();
    assert_eq!(run(&models2).unwrap_err().0, "provider_rate_limited");
    assert_eq!(capped_server.calls(), 1);
    assert!(started.elapsed() < Duration::from_secs(2));

    // 3) #335 invariant: if the lease is stolen before a retry, transport stops
    //    immediately and never sends a second request; commit records `stale`.
    let book3 = Book::new()?;
    book3.capture("r3", "测试重试前租约被抢占时立即中止。", 0)?;
    book3.end()?;
    let steal_ledger = Ledger::open(&book3.ledger.root)?;
    let steal_server = MockHttp::spawn(move |index, _| {
        if index == 0 {
            steal_ledger
                .write(|db| {
                    db.execute("UPDATE jobs SET lease='other-worker'", [])?;
                    Ok(())
                })
                .unwrap();
            return Reply::status(503, "Retry-After: 0\r\n", r#"{"error":"transient"}"#);
        }
        panic!("must never retry after lease was stolen");
    });
    let models3 = book3.models(json!({
        "micro": {
            "local": {
                "protocol": "openai",
                "base_url": steal_server.v1(),
                "model": "fixture",
                "retries": 3
            }
        }
    }))?;
    assert_eq!(run(&models3)?, "stale");
    assert_eq!(steal_server.calls(), 1);
    Ok(())
}

#[test]
fn rerank_slot_scores_reorders_and_enforces_privacy_and_scopes() -> Result<()> {
    let book = Book::new()?;
    let recall_only = book.ledger.pair("reader-normal", &["recall"])?;
    let recall_private = book.ledger.pair("reader-private", &["recall", "private"])?;

    // Unconfigured rerank returns Ok(None).
    let unconfigured = Models::new(&book.ledger, None)?;
    assert_eq!(
        unconfigured.rerank(
            Caller::token(&recall_only),
            "query",
            &["doc a".into(), "doc b".into()],
            0
        )?,
        None
    );

    // Local OpenAI-style /v1/rerank (alternating standard object & TEI bare-array replies).
    let rerank_server = MockHttp::spawn(|index, req| {
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/rerank");
        assert_eq!(req.body["model"], "bge-reranker-v2-m3");
        assert_eq!(req.body["documents"].as_array().unwrap().len(), 3);
        if index == 0 {
            Reply::json(json!({
                "results": [
                    {"index": 2, "relevance_score": 0.91},
                    {"index": 0, "relevance_score": -0.4},
                    {"index": 1, "relevance_score": 0.35}
                ]
            }))
        } else {
            // TEI bare-array reply shape.
            Reply::json(json!([
                {"index": 1, "score": 0.8},
                {"index": 2, "score": 0.1},
                {"index": 0, "score": 0.5}
            ]))
        }
    });
    let models = book.models(json!({
        "rerank": {
            "local": {
                "protocol": "openai",
                "base_url": rerank_server.v1(),
                "model": "bge-reranker-v2-m3"
            }
        }
    }))?;
    let docs = vec!["doc 0".into(), "doc 1".into(), "doc 2".into()];

    let scores = models
        .rerank(Caller::token(&recall_only), "检索测试", &docs, 0)?
        .unwrap();
    assert_eq!(scores.len(), 3);
    assert!((scores[0] - (-0.4)).abs() < 1e-5);
    assert!((scores[1] - 0.35).abs() < 1e-5);
    assert!((scores[2] - 0.91).abs() < 1e-5);

    // Private tier requires `private` scope; denied before any HTTP call.
    assert_eq!(
        models
            .rerank(Caller::token(&recall_only), "私密查询", &docs, 1)
            .unwrap_err()
            .0,
        "permission_denied"
    );
    assert_eq!(rerank_server.calls(), 1);

    // Private tier with `private` scope uses local rerank (TEI bare array reply).
    let private_scores = models
        .rerank(Caller::token(&recall_private), "私密查询", &docs, 1)?
        .unwrap();
    assert!((private_scores[0] - 0.5).abs() < 1e-5);
    assert!((private_scores[1] - 0.8).abs() < 1e-5);
    assert!((private_scores[2] - 0.1).abs() < 1e-5);

    // Secret tier (privacy=2) and credential queries never hit the server.
    assert_eq!(
        models.rerank(Caller::trusted(true), "机密", &docs, 2)?,
        None
    );
    assert_eq!(
        models.rerank(
            Caller::trusted(false),
            "api_key=sk-test1234567890",
            &docs,
            0
        )?,
        None
    );
    assert_eq!(rerank_server.calls(), 2);

    // Remote-only rerank is skipped when caller does not opt into egress, and
    // always skipped for Private.
    let remote_only_path = book.ledger.root.join("rerank-remote.json");
    fs::write(
        &remote_only_path,
        json!({
            "providers": {
                "rerank": {
                    "remote": {
                        "protocol": "openai",
                        "base_url": "https://synthetic.invalid/v1",
                        "model": "jina-reranker",
                        "remote": true
                    }
                }
            },
            "remote_tasks": ["rerank"]
        })
        .to_string(),
    )?;
    let remote_models = Models::new(&book.ledger, Some(&remote_only_path))?;
    assert_eq!(
        remote_models.rerank(Caller::token(&recall_only), "query", &docs, 0)?,
        None
    );
    assert_eq!(
        remote_models.rerank(
            Caller::token_with_egress(&recall_private, true),
            "query",
            &docs,
            1
        )?,
        None
    );
    // Remote rerank rejects raw credentials in docs before making any HTTP call.
    assert!(
        remote_models
            .rerank(
                Caller::token_with_egress(&recall_only, true),
                "query",
                &["password: synthetic-value".into()],
                0
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn desktop_hybrid_routing_serves_private_locally_and_splits_per_task_routes() -> Result<()> {
    let local_chat = MockHttp::spawn(|_, req| {
        if req.method == "GET" && req.path == "/api/tags" {
            return Reply::json(json!({"models":[{"name":"qwen2.5:7b"}]}));
        }
        assert_eq!(req.path, "/api/chat");
        let src = first_source(req.body["messages"][1]["content"].as_str().unwrap());
        Reply::json(json!({
            "message": {"content": json!({"drafts": [episode(&src)]}).to_string()},
            "done_reason": "stop"
        }))
    });
    let local_embed = MockHttp::spawn(|_, req| {
        if req.method == "GET" && req.path == "/api/tags" {
            return Reply::json(json!({"models":[{"name":"bge-m3"}]}));
        }
        assert_eq!(req.path, "/api/embed");
        let n = req.body["input"].as_array().unwrap().len();
        Reply::json(json!({"embeddings": vec![json!([1.0, 0.5]); n]}))
    });
    let local_rerank = MockHttp::spawn(|_, req| {
        if req.method == "GET" && req.path == "/v1/models" {
            return Reply::json(json!({"data":[{"id":"bge-reranker"}]}));
        }
        assert_eq!(req.path, "/v1/rerank");
        Reply::json(json!({"results":[{"index":0,"relevance_score":0.95}]}))
    });

    let book = Book::new()?;
    let desktop = Models::desktop(&book.ledger)?;

    // Hybrid configuration:
    // - Shared remote DeepSeek for micro Normal + local Ollama fallback for Private
    // - Distinct remote Anthropic for dream Normal (inherits shared local Ollama for Private)
    // - Local Ollama for embedding
    // - Local OpenAI-compat for rerank
    let hybrid = json!({
        "mode": "remote",
        "protocol": "openai",
        "base_url": "https://synthetic.invalid/v1",
        "model": "deepseek-chat",
        "key_env": "DEEPSEEK_API_KEY",
        "micro": true,
        "dream": true,
        "at": "21:30",
        "consent": true,
        "local": {
            "protocol": "ollama",
            "base_url": local_chat.base(),
            "model": "qwen2.5:7b",
            "keep_alive": "5m"
        },
        "routes": {
            "dream": {
                "mode": "remote",
                "protocol": "anthropic",
                "base_url": "https://synthetic.invalid",
                "model": "claude-sonnet-fixture",
                "key_env": "ANTHROPIC_API_KEY",
                "consent": true
            },
            "embedding": {
                "mode": "local",
                "protocol": "ollama",
                "base_url": local_embed.base(),
                "model": "bge-m3"
            },
            "rerank": {
                "mode": "local",
                "protocol": "openai",
                "base_url": local_rerank.v1(),
                "model": "bge-reranker"
            }
        }
    });

    let status = desktop.command("configure", &hybrid)?;
    // Consent flags must never leak in status (top-level or per-route).
    assert!(status["config"].get("consent").is_none());
    assert!(status["config"]["routes"]["dream"].get("consent").is_none());
    assert_eq!(status["routes"]["micro"]["normal"]["route"], "remote");
    assert_eq!(status["routes"]["micro"]["private"]["route"], "local");
    assert_eq!(status["routes"]["micro"]["private"]["protocol"], "ollama");
    assert_eq!(status["routes"]["dream"]["normal"]["protocol"], "anthropic");
    assert_eq!(status["routes"]["dream"]["private"]["route"], "local");
    assert_eq!(status["routes"]["embedding"]["normal"]["route"], "local");
    assert_eq!(status["routes"]["embedding"]["private"]["route"], "local");
    assert_eq!(status["routes"]["rerank"]["normal"]["route"], "local");

    // Restart desktop controller: persisted hybrid config must reload cleanly.
    let reopened = Models::desktop(&book.ledger)?;
    assert_eq!(reopened.routes()?, status["routes"]);

    // Private micro evidence is processed locally (NOT stuck in waiting_model!).
    book.capture("p1", "这是一条私密对话，应该走本机 Ollama 整理。", 1)?;
    book.end()?;
    assert_eq!(run(&reopened)?, "completed");
    assert_eq!(local_chat.calls(), 1);
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE privacy=1")?,
        1
    );

    // Local embedding and rerank configured through desktop settings both work.
    assert_eq!(
        reopened.command("ann-rebuild", &json!({"private": true}))?["indexed"],
        1
    );
    let scores = reopened
        .rerank(Caller::trusted(false), "私密", &["候选片段".into()], 1)?
        .unwrap();
    assert!((scores[0] - 0.95).abs() < 1e-5);

    // Validation guards for hybrid desktop settings:
    // 1. Remote per-task route without its own consent is rejected.
    let mut missing_consent = hybrid.clone();
    missing_consent["routes"]["dream"]["consent"] = json!(false);
    assert_eq!(
        reopened
            .command("configure", &missing_consent)
            .unwrap_err()
            .0,
        "remote_consent_required"
    );
    // 2. Local primary cannot also attach a `local` fallback.
    let bad_fallback = json!({
        "mode": "local",
        "base_url": local_chat.v1(),
        "model": "qwen2.5:7b",
        "key_env": "",
        "micro": true,
        "dream": false,
        "at": "21:00",
        "consent": false,
        "local": {"base_url": local_chat.base(), "model": "qwen2.5:7b"}
    });
    assert!(reopened.command("configure", &bad_fallback).is_err());
    // 3. Unsupported protocol for embedding/rerank is rejected.
    let mut bad_proto = hybrid.clone();
    bad_proto["routes"]["embedding"]["protocol"] = json!("anthropic");
    assert_eq!(
        reopened.command("configure", &bad_proto).unwrap_err().0,
        "provider_protocol_unsupported"
    );
    Ok(())
}

#[test]
fn config_validation_rejects_protocol_and_security_violations_and_probes_unreachable() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("val"))?;
    let file = temp.path().join("models.json");

    for invalid in [
        // Anthropic cannot embed or rerank; Ollama & Gemini cannot rerank.
        json!({"providers":{"embedding":{"local":{"protocol":"anthropic","base_url":"http://127.0.0.1:9000","model":"c"}}}}),
        json!({"providers":{"rerank":{"local":{"protocol":"ollama","base_url":"http://127.0.0.1:11434","model":"r"}}}}),
        json!({"providers":{"rerank":{"local":{"protocol":"gemini","base_url":"http://127.0.0.1:9000","model":"r"}}}}),
        // Ollama-only fields rejected on OpenAI.
        json!({"providers":{"micro":{"local":{"protocol":"openai","base_url":"http://127.0.0.1:9000/v1","model":"m","keep_alive":"5m"}}}}),
        json!({"providers":{"micro":{"local":{"protocol":"openai","base_url":"http://127.0.0.1:9000/v1","model":"m","num_ctx":4096}}}}),
        // Gemini model path traversal rejected.
        json!({"providers":{"micro":{"local":{"protocol":"gemini","base_url":"http://127.0.0.1:9000","model":"../evil"}}}}),
        // Bounds checks on retries, max_tokens, temperature, timeout_secs.
        json!({"providers":{"micro":{"local":{"protocol":"openai","base_url":"http://127.0.0.1:9000/v1","model":"m","retries":5}}}}),
        json!({"providers":{"micro":{"local":{"protocol":"openai","base_url":"http://127.0.0.1:9000/v1","model":"m","max_tokens":8}}}}),
        json!({"providers":{"micro":{"local":{"protocol":"openai","base_url":"http://127.0.0.1:9000/v1","model":"m","temperature":2.5}}}}),
        json!({"providers":{"micro":{"local":{"protocol":"openai","base_url":"http://127.0.0.1:9000/v1","model":"m","timeout_secs":301}}}}),
        // Missing model rejected for real routing (only allowed in probe discovery).
        json!({"providers":{"micro":{"local":{"protocol":"ollama","base_url":"http://127.0.0.1:11434"}}}}),
        // Security invariants preserved for every protocol.
        json!({"providers":{"micro":{"local":{"protocol":"ollama","base_url":"http://localhost:11434","model":"qwen2.5:7b"}}}}),
        json!({"providers":{"micro":{"remote":{"protocol":"gemini","base_url":"http://example.invalid","model":"gemini-2.5-flash","remote":true}}}}),
    ] {
        fs::write(&file, serde_json::to_vec(&invalid)?)?;
        assert!(Models::new(&ledger, Some(&file)).is_err(), "{invalid}");
    }

    // Legacy 0.6 config without `protocol` remains valid and probe validates security too.
    assert!(
        Models::probe(&json!({"protocol":"ollama","base_url":"http://localhost:11434"})).is_err()
    );
    assert!(
        Models::probe(
            &json!({"protocol":"gemini","base_url":"http://example.invalid","remote":true})
        )
        .is_err()
    );

    // Probing an endpoint that returns 401 reports reachable=true, ok=false, status=401.
    let unauth = MockHttp::spawn(|_, _| Reply::status(401, "", r#"{"error":"bad_key"}"#));
    let report = Models::probe(&json!({
        "protocol": "openai",
        "base_url": unauth.v1(),
        "model": "gpt-fixture",
        "timeout_secs": 2
    }))?;
    assert_eq!(report["ok"], false);
    assert_eq!(report["reachable"], true);
    assert_eq!(report["status"], 401);
    assert_eq!(report["error"], "provider_failed");

    // probe_all inspects every configured route.
    let ok_server = MockHttp::spawn(|_, _| Reply::json(json!({"models":[{"name":"qwen2.5:7b"}]})));
    fs::write(
        &file,
        json!({
            "providers": {
                "micro": {"local": {"protocol": "ollama", "base_url": ok_server.base(), "model": "qwen2.5:7b"}},
                "rerank": {"local": {"protocol": "openai", "base_url": unauth.v1(), "model": "r"}}
            }
        })
        .to_string(),
    )?;
    let models = Models::new(&ledger, Some(&file))?;
    let all = models.probe_all()?;
    assert_eq!(all["micro"]["local"]["ok"], true);
    assert_eq!(all["rerank"]["local"]["ok"], false);
    assert_eq!(all["rerank"]["local"]["status"], 401);
    Ok(())
}

#[test]
fn legacy_config_keeps_06_payload_and_dream_sends_dream_schema_with_fallback() -> Result<()> {
    // 1. Legacy 0.6 config (no `protocol` field) sends exact 0.6 OpenAI payload
    //    without `json_schema` and without implicit retries.
    let legacy_server = MockHttp::spawn(|_, req| {
        assert_eq!(req.path, "/v1/chat/completions");
        assert_eq!(req.body["model"], "legacy-fixture");
        assert_eq!(req.body["temperature"], 0);
        assert_eq!(req.body["max_tokens"], 2400);
        assert!(req.body.get("response_format").is_none());
        let src = first_source(req.body["messages"][1]["content"].as_str().unwrap());
        Reply::json(
            json!({"choices":[{"message":{"content":json!({"drafts":[episode(&src)]}).to_string()}}]}),
        )
    });
    let book = Book::new()?;
    book.capture("l1", "兼容 0.6 无 protocol 配置的会话沉淀。", 0)?;
    book.end()?;
    let models = book.models(json!({
        "micro": {"local": {"base_url": legacy_server.v1(), "model": "legacy-fixture"}}
    }))?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(legacy_server.calls(), 1);

    // 2. Dream with `protocol: "openai"` sends dream-specific JSON Schema (incl.
    //    merge_of/merge_subject and dream kinds) and falls back to plain text on 422.
    let dream_server = MockHttp::spawn(|index, req| {
        if index == 0 {
            let item = &req.body["response_format"]["json_schema"]["schema"]["properties"]["drafts"]
                ["items"];
            assert_eq!(
                item["properties"]["kind"]["enum"],
                json!(["insight", "care", "experience", "soul", "user", "fact"])
            );
            assert!(item["properties"].get("merge_of").is_some());
            assert!(item["properties"].get("merge_subject").is_some());
            return Reply::status(422, "", r#"{"error":"schema_rejected"}"#);
        }
        assert!(req.body.get("response_format").is_none());
        Reply::json(json!({"choices":[{"message":{"content":r#"{"drafts":[]}"#}}]}))
    });
    let dream_models = book.models(json!({
        "dream": {
            "local": {
                "protocol": "openai",
                "base_url": dream_server.v1(),
                "model": "dream-fixture"
            }
        }
    }))?;
    let dream_result = dream_models.command("run-dream", &json!({}))?;
    assert_eq!(dream_result["status"], "completed");
    assert_eq!(dream_server.calls(), 2);
    Ok(())
}

#[test]
fn revoking_models_during_retry_backoff_aborts_promptly() -> Result<()> {
    let book = Book::new()?;
    book.capture("rv1", "测试在退避等待期间撤回授权立即中止重试。", 0)?;
    book.end()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let server = MockHttp::spawn(move |index, _| {
        if index == 0 {
            let _ = tx.send(());
            // Request a 10s wait; revocation must wake and abort well under 1s.
            return Reply::status(429, "Retry-After: 10\r\n", r#"{"error":"slow"}"#);
        }
        panic!("must never send retry after revocation");
    });
    let models = Arc::new(book.models(json!({
        "micro": {
            "local": {
                "protocol": "openai",
                "base_url": server.v1(),
                "model": "fixture",
                "retries": 2
            }
        }
    }))?);
    let worker_models = Arc::clone(&models);
    let started = Instant::now();
    let worker = thread::spawn(move || worker_models.command("run-jobs", &json!({})));
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    thread::sleep(Duration::from_millis(50));
    models.revoke();
    let err = worker.join().unwrap().unwrap_err();
    assert_eq!(err.0, "provider_unconfigured");
    assert_eq!(server.calls(), 1);
    assert!(started.elapsed() < Duration::from_secs(2));
    Ok(())
}
