//! Integration tests for REST v1 (`/v1/*`), OpenAPI 3.1 (`/v1/openapi.json`),
//! MCP Streamable HTTP (`/mcp`), MCP Resources (`evernook://views/*`, `evernook://topics/*`),
//! and scope-gated opt-in write tools (`remember`, `propose_fact`, `forget`).
use evernook_host::serve;
use evernook_memory::{self as memory, propose};
use evernook_storage::{Ledger, Result};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::Duration,
};

struct RawResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl RawResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "expected JSON body (status {}), got {:?}: {e}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

fn http_send(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> RawResponse {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Host"));
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if !has_host {
        req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(bytes) = body {
        req.push_str(&format!("Content-Length: {}\r\n", bytes.len()));
    }
    req.push_str("Connection: close\r\n\r\n");

    let mut packet = req.into_bytes();
    if let Some(bytes) = body {
        packet.extend_from_slice(bytes);
    }
    stream.write_all(&packet).unwrap();

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    assert!(reader.read_line(&mut status_line).unwrap() > 0);
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut resp_headers = HashMap::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_len = val.parse().unwrap();
            }
            resp_headers.insert(key, val);
        }
    }
    let mut resp_body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut resp_body).unwrap();
    }
    RawResponse {
        status,
        headers: resp_headers,
        body: resp_body,
    }
}

fn json_req(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    extra_headers: &[(&str, &str)],
    payload: Option<&Value>,
) -> RawResponse {
    let mut hdrs: Vec<(&str, String)> = Vec::new();
    if let Some(tok) = token {
        hdrs.push(("Authorization", format!("Bearer {tok}")));
    }
    let bytes = payload.map(|v| serde_json::to_vec(v).unwrap());
    if bytes.is_some() {
        hdrs.push(("Content-Type", "application/json".into()));
    }
    for &(k, v) in extra_headers {
        hdrs.push((k, v.to_owned()));
    }
    let borrowed: Vec<(&str, &str)> = hdrs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    http_send(port, method, path, &borrowed, bytes.as_deref())
}

fn start_full_server(ledger: &Ledger) -> evernook_host::Server {
    let book = ledger.clone();
    serve(ledger, 0, move |token, op, args| match op {
        "capture" | "capture.turn" | "capture.receipt" | "stream.append" | "stream.read"
        | "pin" | "evidence" => book.rpc(token, op, args),
        "entity" => {
            book.read(|db| evernook_storage::authorize(db, token, "recall"))?;
            Ok(json!({
                "entities": [{
                    "id": args["id"].as_str().unwrap_or("ent:aaaaaaaaaaaaaaaaaaaaaaaa"),
                    "canonical": args["name"].as_str().unwrap_or("ZX-901"),
                    "kind": args["kind"].as_str().unwrap_or("code"),
                    "privacy": 0,
                    "aliases": [],
                    "mentions": [],
                    "edges": []
                }],
                "truncated": false
            }))
        }
        "entity_timeline" => {
            book.read(|db| evernook_storage::authorize(db, token, "recall"))?;
            Ok(json!({
                "entities": [{
                    "id": args["id"].as_str().unwrap_or("ent:aaaaaaaaaaaaaaaaaaaaaaaa"),
                    "canonical": args["name"].as_str().unwrap_or("ZX-901"),
                    "kind": args["kind"].as_str().unwrap_or("code"),
                    "privacy": 0
                }],
                "events": [{"valid_at": args["valid_at"], "include_historical": args["include_historical"]}],
                "edges": [],
                "truncated": false
            }))
        }
        "context" | "read_items" | "fact" | "read_fact" | "read_topic" | "memory_map"
        | "browse" | "proposal.list" | "proposal.decide" => memory::rpc(&book, token, op, args),
        _ => Err("unknown_operation".into()),
    })
    .unwrap()
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[test]
fn rest_v1_enforces_origin_host_auth_scopes_and_covers_all_routes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ledger = Ledger::create(tmp.path().join("rest"))?;
    let reader_tok = ledger.pair("reader", &["recall"])?;
    let writer_tok = ledger.pair("writer", &["capture"])?;
    let confirm_tok = ledger.pair("approver", &["confirm"])?;
    let browse_tok = ledger.pair("browser", &["browse"])?;
    let server = start_full_server(&ledger);
    let port = server.port();

    // 1. OpenAPI 3.1 JSON spec served without Bearer auth, with Origin/Host protection.
    let spec_resp = json_req(port, "GET", "/v1/openapi.json", None, &[], None);
    assert_eq!(spec_resp.status, 200);
    let spec = spec_resp.json();
    assert_eq!(spec["openapi"], "3.1.0");
    assert!(spec["paths"]["/v1/recall"]["post"].is_object());
    assert!(spec["paths"]["/mcp"]["post"].is_object());

    // Browser Origin header & wrong Host header must be rejected on REST and MCP alike.
    for path in ["/v1/health", "/v1/openapi.json", "/mcp"] {
        let with_origin = json_req(
            port,
            "GET",
            path,
            Some(&reader_tok),
            &[("Origin", "https://evil.example")],
            None,
        );
        assert_eq!(with_origin.status, 403, "origin must be rejected on {path}");
        assert_eq!(with_origin.json()["error"]["code"], "forbidden_origin");

        let bad_host = http_send(
            port,
            "GET",
            path,
            &[
                ("Host", "rebind.example"),
                ("Authorization", &format!("Bearer {reader_tok}")),
            ],
            None,
        );
        assert_eq!(bad_host.status, 403, "bad host must be rejected on {path}");
        assert_eq!(bad_host.json()["error"]["code"], "forbidden_origin");
    }

    // 2. Missing or bogus Bearer token -> 401 with structured error envelope.
    let no_auth = json_req(port, "GET", "/v1/health", None, &[], None);
    assert_eq!(no_auth.status, 401);
    assert_eq!(no_auth.json()["error"]["code"], "unauthorized");

    let bad_auth = json_req(
        port,
        "GET",
        "/v1/health",
        Some("invalid-token-xyz"),
        &[],
        None,
    );
    assert_eq!(bad_auth.status, 401);
    assert_eq!(bad_auth.json()["error"]["code"], "unauthorized");

    // 3. GET /v1/health returns entry & scopes.
    let health = json_req(port, "GET", "/v1/health", Some(&reader_tok), &[], None);
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["status"], "ok");
    assert_eq!(health.json()["entry"], "reader");
    assert_eq!(health.json()["scopes"], json!(["recall"]));

    // 4. Scope enforcement: recall-only token cannot capture, confirm, or browse.
    let forbidden_write = json_req(
        port,
        "POST",
        "/v1/evidence",
        Some(&reader_tok),
        &[],
        Some(&json!({"session":"s1","source":"e1","role":"user","text":"合成测试"})),
    );
    assert_eq!(forbidden_write.status, 403);
    assert_eq!(forbidden_write.json()["error"]["code"], "permission_denied");

    let forbidden_proposals = json_req(port, "GET", "/v1/proposals", Some(&reader_tok), &[], None);
    assert_eq!(forbidden_proposals.status, 403);
    assert_eq!(
        forbidden_proposals.json()["error"]["code"],
        "permission_denied"
    );

    let forbidden_changes = json_req(port, "GET", "/v1/changes", Some(&reader_tok), &[], None);
    assert_eq!(forbidden_changes.status, 403);
    assert_eq!(
        forbidden_changes.json()["error"]["code"],
        "permission_denied"
    );

    // 5. POST /v1/evidence + POST /v1/turns + GET /v1/evidence/{id}.
    let ev_text = "蓝图编号是 ZX-901。";
    let ev_resp = json_req(
        port,
        "POST",
        "/v1/evidence",
        Some(&writer_tok),
        &[],
        Some(&json!({
            "session": "rest-s1",
            "source": "ev-1",
            "role": "user",
            "text": ev_text,
            "receipt_details": true
        })),
    );
    assert_eq!(ev_resp.status, 200);
    let ev_id = ev_resp.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(ev_resp.json()["created"], true);

    // Conflicting replay returns 409 Conflict.
    let conflict = json_req(
        port,
        "POST",
        "/v1/evidence",
        Some(&writer_tok),
        &[],
        Some(&json!({
            "session": "rest-s1",
            "source": "ev-1",
            "role": "user",
            "text": "不同的文本"
        })),
    );
    assert_eq!(conflict.status, 409);
    assert_eq!(conflict.json()["error"]["code"], "source_conflict");

    let turn_resp = json_req(
        port,
        "POST",
        "/v1/turns",
        Some(&writer_tok),
        &[],
        Some(&json!({
            "session": "rest-s1",
            "turn": "t1",
            "user": "集合点在松影阁。",
            "assistant": "好的，已记录集合点在松影阁。"
        })),
    );
    assert_eq!(turn_resp.status, 200);
    assert_eq!(turn_resp.json()["created"], true);

    let fetched = json_req(
        port,
        "GET",
        &format!("/v1/evidence/{ev_id}"),
        Some(&reader_tok),
        &[],
        None,
    );
    assert_eq!(fetched.status, 200);
    assert_eq!(fetched.json()["text"], ev_text);

    // 6. Proposals lifecycle: GET /v1/proposals + POST /v1/proposals/{id}/decision.
    let prop_id = ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "blueprint_code",
                "text": "蓝图编号是 ZX-901。",
                "review_required": true,
                "refs": [{"id": ev_id, "start": 0, "end": ev_text.chars().count(), "quote": ev_text}]
            }),
        )
    })?;
    let list = json_req(port, "GET", "/v1/proposals", Some(&confirm_tok), &[], None);
    assert_eq!(list.status, 200);
    assert_eq!(list.json().as_array().unwrap().len(), 1);
    assert_eq!(list.json()[0]["id"], prop_id);

    // Capture an approval receipt via POST /v1/evidence and confirm via POST /v1/proposals/{id}/decision.
    let approval_ev = json_req(
        port,
        "POST",
        "/v1/evidence",
        Some(&writer_tok),
        &[],
        Some(&json!({
            "session": "rest-s1",
            "source": "approve-1",
            "role": "user",
            "text": "确认采纳蓝图编号",
            "proposal": prop_id,
            "approve": true
        })),
    );
    assert_eq!(approval_ev.status, 200);
    let approval_id = approval_ev.json()["id"].as_str().unwrap().to_owned();

    let decide = json_req(
        port,
        "POST",
        &format!("/v1/proposals/{prop_id}/decision"),
        Some(&confirm_tok),
        &[],
        Some(&json!({"approval_id": approval_id, "accept": true})),
    );
    assert_eq!(decide.status, 200);
    assert_eq!(decide.json()["decided"], true);

    // 7. POST /v1/recall (full + progressive disclosure detail=index), POST /v1/items,
    //    GET /v1/map, GET /v1/topics/{topic}, GET /v1/facts/{slot},
    //    GET /v1/entities/{entity}, GET /v1/entities/{entity}/timeline.
    let recall = json_req(
        port,
        "POST",
        "/v1/recall",
        Some(&reader_tok),
        &[],
        Some(&json!({"query": "ZX-901"})),
    );
    assert_eq!(recall.status, 200);
    assert!(recall.json().to_string().contains("ZX-901"));

    let recall_index = json_req(
        port,
        "POST",
        "/v1/recall",
        Some(&reader_tok),
        &[],
        Some(&json!({"query": "ZX-901", "detail": "index"})),
    );
    assert_eq!(recall_index.status, 200);
    assert_eq!(recall_index.json()["detail"], "index");
    assert_eq!(recall_index.json()["memories"][0]["id"], prop_id);
    assert!(recall_index.json()["memories"][0]["abstract"].is_string());

    let items = json_req(
        port,
        "POST",
        "/v1/items",
        Some(&reader_tok),
        &[],
        Some(&json!({"ids": [prop_id], "include_quotes": true})),
    );
    assert_eq!(items.status, 200);
    assert_eq!(items.json()["items"][0]["text"], "蓝图编号是 ZX-901。");
    assert_eq!(
        items.json()["items"][0]["quotes"].as_array().unwrap().len(),
        1
    );

    let ent_by_name = json_req(
        port,
        "GET",
        "/v1/entities/ZX-901?kind=code",
        Some(&reader_tok),
        &[],
        None,
    );
    assert_eq!(ent_by_name.status, 200);
    assert_eq!(ent_by_name.json()["entities"][0]["canonical"], "ZX-901");
    assert_eq!(ent_by_name.json()["entities"][0]["kind"], "code");

    let ent_timeline = json_req(
        port,
        "GET",
        "/v1/entities/ent%3A0123456789abcdef01234567/timeline?include_historical=false",
        Some(&reader_tok),
        &[],
        None,
    );
    assert_eq!(ent_timeline.status, 200);
    assert_eq!(
        ent_timeline.json()["entities"][0]["id"],
        "ent:0123456789abcdef01234567"
    );
    assert_eq!(
        ent_timeline.json()["events"][0]["include_historical"],
        false
    );

    let map = json_req(
        port,
        "GET",
        "/v1/map?budget=4096",
        Some(&reader_tok),
        &[],
        None,
    );
    assert_eq!(map.status, 200);
    assert!(!map.json()["topic_index"].as_array().unwrap().is_empty());

    let encoded_topic = encode_uri_component("事实资料");
    let topic = json_req(
        port,
        "GET",
        &format!("/v1/topics/{encoded_topic}?budget=8192"),
        Some(&reader_tok),
        &[],
        None,
    );
    assert_eq!(topic.status, 200);
    assert!(topic.json().to_string().contains("ZX-901"));

    let fact = json_req(
        port,
        "GET",
        "/v1/facts/blueprint_code?include_quotes=true",
        Some(&reader_tok),
        &[],
        None,
    );
    assert_eq!(fact.status, 200);
    assert_eq!(fact.json()["fact"]["text"], "蓝图编号是 ZX-901。");
    assert_eq!(fact.json()["quotes"].as_array().unwrap().len(), 1);

    // 8. GET /v1/changes (browse scope).
    let changes = json_req(
        port,
        "GET",
        "/v1/changes?limit=20",
        Some(&browse_tok),
        &[],
        None,
    );
    assert_eq!(changes.status, 200);
    assert!(!changes.json()["items"].as_array().unwrap().is_empty());
    assert!(changes.json()["next_cursor"].is_string());

    Ok(())
}

#[test]
fn mcp_streamable_http_supports_sessions_resources_and_strict_write_gating() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ledger = Ledger::create(tmp.path().join("mcp-http"))?;
    let reader_tok = ledger.pair("mcp-reader", &["recall"])?;
    let writer_tok = ledger.pair("mcp-writer", &["recall", "capture"])?;
    let other_writer_tok = ledger.pair("other-writer", &["capture"])?;
    let server = start_full_server(&ledger);
    let port = server.port();

    // Seed one confirmed Normal fact + one Private evidence (which must never leak into resources).
    let seed_ev = ledger.capture(
        &other_writer_tok,
        &json!({
            "session": "seed",
            "source": "s1",
            "role": "user",
            "text": "会议室编号是 RM-404。"
        }),
    )?;
    let seed_id = seed_ev["id"].as_str().unwrap().to_owned();
    let fact_id = ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "room_code",
                "text": "会议室编号是 RM-404。",
                "review_required": true,
                "refs": [{"id": seed_id, "start": 0, "end": "会议室编号是 RM-404。".chars().count(), "quote": "会议室编号是 RM-404。"}]
            }),
        )
    })?;
    memory::owner(
        &ledger,
        "owner_decide",
        &json!({"id": fact_id, "accept": true}),
    )?;
    ledger.capture(
        &other_writer_tok,
        &json!({
            "session": "seed",
            "source": "priv-1",
            "role": "user",
            "text": "私密代号 SECRET-PRIVATE-99",
            "privacy": 1
        }),
    )?;

    // 1. Initialize recall-only session on POST /mcp -> receives Mcp-Session-Id.
    let init = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-11-25"}
        })),
    );
    assert_eq!(init.status, 200);
    let session_id = init
        .headers
        .get("mcp-session-id")
        .expect("Mcp-Session-Id response header")
        .clone();
    assert!(init.json()["result"]["capabilities"]["resources"].is_object());
    assert!(init.json()["result"]["capabilities"]["tools"].is_object());

    // Notification returns 202 Accepted with empty body.
    let notif = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})),
    );
    assert_eq!(notif.status, 202);
    assert!(notif.body.is_empty());

    // Recall-only token sees ONLY the 6 read-only tools (bilingual descriptions), never write tools.
    let list_read = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})),
    );
    assert_eq!(list_read.status, 200);
    let read_tools = list_read.json()["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    let read_names: Vec<&str> = read_tools
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        read_names,
        [
            "recall",
            "memory_map",
            "read_topic",
            "read_fact",
            "read_items",
            "entity"
        ]
    );
    assert!(
        read_tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    assert!(
        read_tools[0]["description"]
            .as_str()
            .unwrap()
            .contains("Recall")
    );
    assert!(
        read_tools[0]["description"]
            .as_str()
            .unwrap()
            .contains("按问题召回")
    );

    // Call new read-only tools `recall(detail="index")`, `read_items`, and `entity` over HTTP MCP.
    let mcp_index = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {"name": "recall", "arguments": {"query": "RM-404", "detail": "index"}}
        })),
    );
    assert_eq!(mcp_index.status, 200);
    assert_eq!(mcp_index.json()["result"]["isError"], false);
    assert_eq!(
        mcp_index.json()["result"]["structuredContent"]["memories"][0]["id"],
        fact_id
    );

    let mcp_items = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {"name": "read_items", "arguments": {"ids": [fact_id], "include_quotes": true}}
        })),
    );
    assert_eq!(mcp_items.status, 200);
    assert_eq!(mcp_items.json()["result"]["isError"], false);
    assert_eq!(
        mcp_items.json()["result"]["structuredContent"]["items"][0]["text"],
        "会议室编号是 RM-404。"
    );

    let mcp_entity = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {"name": "entity", "arguments": {"name": "RM-404", "timeline": true}}
        })),
    );
    assert_eq!(mcp_entity.status, 200);
    assert_eq!(mcp_entity.json()["result"]["isError"], false);
    assert_eq!(
        mcp_entity.json()["result"]["structuredContent"]["entities"][0]["canonical"],
        "RM-404"
    );

    // Calling a write tool with recall-only token is rejected (-32602 Unknown tool).
    let denied_write = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "remember", "arguments": {"text": "should fail"}}
        })),
    );
    assert_eq!(denied_write.status, 200);
    assert_eq!(denied_write.json()["error"]["code"], -32602);

    // 2. Resources list, templates, and read (views + topics, Normal egress only).
    let res_list = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({"jsonrpc": "2.0", "id": 4, "method": "resources/list"})),
    );
    assert_eq!(res_list.status, 200);
    let uris: Vec<String> = res_list.json()["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap().to_owned())
        .collect();
    for expected in [
        "evernook://views/soul",
        "evernook://views/user",
        "evernook://views/active",
        "evernook://views/memory",
        "evernook://topics/事实资料",
    ] {
        assert!(
            uris.iter().any(|u| u == expected),
            "missing resource {expected}"
        );
    }

    let read_memory_view = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "resources/read",
            "params": {"uri": "evernook://views/memory"}
        })),
    );
    assert_eq!(read_memory_view.status, 200);
    let mem_text = read_memory_view.json()["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(mem_text.contains("事实资料"));
    assert!(!mem_text.contains("SECRET-PRIVATE-99"));

    let read_topic_res = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "resources/read",
            "params": {"uri": "evernook://topics/事实资料"}
        })),
    );
    assert_eq!(read_topic_res.status, 200);
    assert!(
        read_topic_res.json()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("RM-404")
    );

    // Session ID is bound to the issuing token: another token cannot hijack it.
    let hijack = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({"jsonrpc": "2.0", "id": 7, "method": "ping"})),
    );
    assert_eq!(hijack.status, 404);

    // GET /mcp with Accept: text/event-stream succeeds for valid session; without it returns 405.
    let get_no_sse = json_req(
        port,
        "GET",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        None,
    );
    assert_eq!(get_no_sse.status, 405);
    let get_sse = json_req(
        port,
        "GET",
        "/mcp",
        Some(&reader_tok),
        &[
            ("Mcp-Session-Id", &session_id),
            ("Accept", "text/event-stream"),
        ],
        None,
    );
    assert_eq!(get_sse.status, 200);
    assert!(get_sse.headers["content-type"].starts_with("text/event-stream"));

    // DELETE /mcp terminates the session.
    let del = json_req(
        port,
        "DELETE",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        None,
    );
    assert_eq!(del.status, 204);
    let after_del = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &session_id)],
        Some(&json!({"jsonrpc": "2.0", "id": 8, "method": "ping"})),
    );
    assert_eq!(after_del.status, 404);

    // 3. Opt-in write tools for a `capture`-scoped token (`remember`, `propose_fact`, `forget`).
    let w_init = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[],
        Some(&json!({"jsonrpc": "2.0", "id": 10, "method": "initialize"})),
    );
    assert_eq!(w_init.status, 200);
    let w_sid = w_init.headers["mcp-session-id"].clone();

    let list_write = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &w_sid)],
        Some(&json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list"})),
    );
    let write_names: Vec<String> = list_write.json()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        write_names,
        [
            "recall",
            "memory_map",
            "read_topic",
            "read_fact",
            "read_items",
            "entity",
            "remember",
            "propose_fact",
            "forget"
        ]
    );

    // Call `remember` -> captures evidence owned by `mcp-writer`.
    let note_text = "测试设备编号是 DEV-808。";
    let remembered = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &w_sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "remember",
                "arguments": {"text": note_text, "session": "mcp-s1", "source": "n1"}
            }
        })),
    );
    assert_eq!(remembered.status, 200);
    assert_eq!(remembered.json()["result"]["isError"], false);
    let own_ev_id = remembered.json()["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Call `propose_fact` citing own evidence -> creates a PENDING proposal (never auto-confirms).
    let proposed = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &w_sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "propose_fact",
                "arguments": {
                    "slot": "device_code",
                    "text": "测试设备编号是 DEV-808。",
                    "evidence_id": own_ev_id,
                    "quote": "测试设备编号是 DEV-808。"
                }
            }
        })),
    );
    assert_eq!(proposed.status, 200);
    assert_eq!(proposed.json()["result"]["isError"], false);
    let prop_receipt = &proposed.json()["result"]["structuredContent"];
    assert_eq!(prop_receipt["state"], "pending");
    let created_prop_id = prop_receipt["proposal_id"].as_str().unwrap().to_owned();

    // Verify in ledger that proposal is strictly `pending` (not auto-confirmed).
    ledger.read(|db| {
        let state: String = db.query_row(
            "SELECT state FROM memories WHERE id=?",
            [&created_prop_id],
            |r| r.get(0),
        )?;
        assert_eq!(state, "pending");
        Ok(())
    })?;

    // `propose_fact` citing ANOTHER entry's evidence must fail.
    let cross_entry_prop = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &w_sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "propose_fact",
                "arguments": {
                    "slot": "stolen_room",
                    "text": "会议室编号是 RM-404。",
                    "evidence_id": seed_id,
                    "quote": "会议室编号是 RM-404。"
                }
            }
        })),
    );
    assert_eq!(cross_entry_prop.json()["result"]["isError"], true);

    // `forget` on ANOTHER entry's evidence must fail (scoped strictly to caller's own entry).
    let cross_entry_forget = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &w_sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "tools/call",
            "params": {"name": "forget", "arguments": {"evidence_id": seed_id}}
        })),
    );
    assert_eq!(cross_entry_forget.json()["result"]["isError"], true);

    // `forget` on caller's OWN evidence suppresses it.
    let own_forget = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &w_sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 16,
            "method": "tools/call",
            "params": {"name": "forget", "arguments": {"evidence_id": own_ev_id}}
        })),
    );
    assert_eq!(own_forget.json()["result"]["isError"], false);
    assert_eq!(
        own_forget.json()["result"]["structuredContent"]["suppressed"],
        true
    );
    ledger.read(|db| {
        let hidden: i64 = db.query_row(
            "SELECT hidden FROM evidence WHERE id=?",
            [&own_ev_id],
            |r| r.get(0),
        )?;
        assert_eq!(hidden, 1);
        Ok(())
    })?;

    // Immediate recall after `forget` must not return the suppressed evidence.
    let recall_after_forget = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &w_sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 17,
            "method": "tools/call",
            "params": {"name": "recall", "arguments": {"query": "DEV-808", "deep": true}}
        })),
    );
    assert_eq!(recall_after_forget.status, 200);
    assert!(!recall_after_forget.json().to_string().contains("DEV-808"));

    Ok(())
}

#[test]
fn mcp_http_matches_stdio_matched_profiles_and_entity_schema_defaults() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ledger = Ledger::create(tmp.path().join("mcp-http-matched"))?;
    let writer_tok = ledger.pair("writer", &["capture"])?;
    let reader_tok = ledger.pair("reader", &["recall"])?;

    let old_text = "展厅集合点在北门 GT-101。";
    let old_ev = ledger.capture(
        &writer_tok,
        &json!({"session":"s1","source":"old","role":"user","text":old_text}),
    )?;
    let old_fact = ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "hall_gate",
                "text": old_text,
                "valid_at": "2025-01-01T00:00:00Z",
                "refs": [{"id": old_ev["id"], "start": 0, "end": old_text.chars().count(), "quote": old_text}]
            }),
        )
    })?;
    memory::owner(
        &ledger,
        "owner_decide",
        &json!({"id": old_fact, "accept": true}),
    )?;

    let new_text = "展厅集合点改到南门 GT-202。";
    let new_ev = ledger.capture(
        &writer_tok,
        &json!({"session":"s1","source":"new","role":"user","text":new_text}),
    )?;
    let new_fact = ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "hall_gate",
                "action": "change",
                "target": old_fact,
                "text": new_text,
                "valid_at": "2025-06-01T00:00:00Z",
                "refs": [{"id": new_ev["id"], "start": 0, "end": new_text.chars().count(), "quote": new_text}]
            }),
        )
    })?;
    memory::owner(
        &ledger,
        "owner_decide",
        &json!({"id": new_fact, "accept": true}),
    )?;

    // Wire real `memory::rpc` for all read ops including `entity` and `entity_timeline`.
    let book = ledger.clone();
    let server = serve(&ledger, 0, move |token, op, args| {
        if op == "context" {
            assert_eq!(
                args["matched_profiles"], true,
                "HTTP /mcp must pass matched_profiles=true like stdio"
            );
        }
        memory::rpc(&book, token, op, args)
    })?;
    let port = server.port();

    let init = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[],
        Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"})),
    );
    assert_eq!(init.status, 200);
    let sid = init.headers["mcp-session-id"].clone();

    let expected_key = format!("fact:{new_fact}");
    let expected_old_key = format!("fact:{old_fact}");

    // 1. `recall` returns `structuredContent.fact_keys` matching stdio `--matched-profiles`.
    let recall = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "recall", "arguments": {"query": "GT-202"}}
        })),
    );
    assert_eq!(recall.status, 200);
    assert_eq!(recall.json()["result"]["isError"], false);
    assert_eq!(
        recall.json()["result"]["structuredContent"]["fact_keys"],
        json!([expected_key])
    );

    // 2. `read_topic` returns `structuredContent.fact_keys`.
    let topic = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "read_topic", "arguments": {"topic": "事实资料"}}
        })),
    );
    assert_eq!(topic.status, 200);
    assert_eq!(topic.json()["result"]["isError"], false);
    assert_eq!(
        topic.json()["result"]["structuredContent"]["fact_keys"],
        json!([expected_key])
    );

    // 3. `read_fact(previous=true, include_quotes=true)` returns `structuredContent.history`.
    let history = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "read_fact",
                "arguments": {
                    "slot": expected_key,
                    "previous": true,
                    "include_quotes": true
                }
            }
        })),
    );
    assert_eq!(history.status, 200);
    assert_eq!(history.json()["result"]["isError"], false);
    let hist = &history.json()["result"]["structuredContent"]["history"];
    assert_eq!(hist["slot"], expected_key);
    assert_eq!(hist["fact_key"], expected_old_key);
    assert_eq!(hist["text"], old_text);
    assert_eq!(hist["quotes"][0]["text"], old_text);

    // Carry the historical index's instant into the full read without granting today's version.
    let lookup = |id: u64, name: &str, arguments: Value| {
        let reply = json_req(
            port,
            "POST",
            "/mcp",
            Some(&reader_tok),
            &[("Mcp-Session-Id", &sid)],
            Some(&json!({
                "jsonrpc":"2.0", "id":id, "method":"tools/call",
                "params":{"name":name, "arguments":arguments}
            })),
        );
        assert_eq!(reply.status, 200);
        let body = reply.json();
        assert_eq!(body["result"]["isError"], false, "{body}");
        body["result"]["structuredContent"].clone()
    };
    let index = lookup(
        6,
        "recall",
        json!({"query":"GT-101", "detail":"index", "as_of":"2025-02-01T00:00:00Z"}),
    );
    let old_id = &index["memories"][0]["id"];
    assert_eq!(*old_id, old_fact);
    let items = lookup(
        7,
        "read_items",
        json!({"ids":[old_id,new_fact], "as_of":index["as_of"], "include_quotes":true}),
    );
    assert_eq!(items["as_of"], index["as_of"]);
    assert_eq!(items["items"].as_array().unwrap().len(), 1);
    assert_eq!(items["items"][0]["id"], old_fact);
    assert_eq!(items["items"][0]["quotes"][0]["text"], old_text);
    assert_eq!(
        lookup(8, "read_items", json!({"ids":[old_id],"as_of":null}))["items"],
        json!([])
    );

    // 4. `entity` with exact materialized schema defaults succeeds over HTTP `/mcp`.
    let entity = json_req(
        port,
        "POST",
        "/mcp",
        Some(&reader_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "entity",
                "arguments": {
                    "name": "GT-202",
                    "timeline": false,
                    "valid_at": null,
                    "known_at": null,
                    "include_historical": true
                }
            }
        })),
    );
    assert_eq!(entity.status, 200);
    assert_eq!(entity.json()["result"]["isError"], false);
    assert_eq!(
        entity.json()["result"]["structuredContent"]["entities"][0]["canonical"],
        "gt-202"
    );

    Ok(())
}

#[test]
fn mcp_forget_rejects_private_and_secret_evidence_owned_by_same_entry() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ledger = Ledger::create(tmp.path().join("mcp-forget-privacy"))?;
    ledger.init_vault("synthetic-vault-passphrase")?;
    let writer_tok = ledger.pair("mcp-writer", &["recall", "capture"])?;
    let server = start_full_server(&ledger);
    let port = server.port();

    let normal_id = ledger.capture(
        &writer_tok,
        &json!({
            "session": "priv-s",
            "source": "n0",
            "role": "user",
            "text": "普通样例记录 NORM-101。",
            "privacy": 0
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let private_id = ledger.capture(
        &writer_tok,
        &json!({
            "session": "priv-s",
            "source": "p1",
            "role": "user",
            "text": "私密样例记录 PRIV-102。",
            "privacy": 1
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let secret_id = ledger.capture(
        &writer_tok,
        &json!({
            "session": "priv-s",
            "source": "s2",
            "role": "user",
            "text": "封存样例记录 SEC-103。",
            "privacy": 2
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let init = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[],
        Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"})),
    );
    assert_eq!(init.status, 200);
    let sid = init.headers["mcp-session-id"].clone();

    // Private (privacy=1) and Secret (privacy=2) owned by the SAME entry must both
    // fail identically with not_found and remain unhidden.
    for (req_id, ev_id) in [(2, &private_id), (3, &secret_id)] {
        let resp = json_req(
            port,
            "POST",
            "/mcp",
            Some(&writer_tok),
            &[("Mcp-Session-Id", &sid)],
            Some(&json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": {"name": "forget", "arguments": {"evidence_id": ev_id}}
            })),
        );
        assert_eq!(resp.status, 200);
        assert_eq!(resp.json()["result"]["isError"], true);
        let msg = resp.json()["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(msg.contains("not_found"), "unexpected error: {msg}");
    }

    // Normal (privacy=0) owned by the same entry still succeeds.
    let ok = json_req(
        port,
        "POST",
        "/mcp",
        Some(&writer_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {"name": "forget", "arguments": {"evidence_id": normal_id}}
        })),
    );
    assert_eq!(ok.status, 200);
    assert_eq!(ok.json()["result"]["isError"], false);
    assert_eq!(ok.json()["result"]["structuredContent"]["suppressed"], true);

    ledger.read(|db| {
        for (ev_id, expected_hidden) in [(&normal_id, 1), (&private_id, 0), (&secret_id, 0)] {
            let hidden: i64 =
                db.query_row("SELECT hidden FROM evidence WHERE id=?", [ev_id], |r| {
                    r.get(0)
                })?;
            assert_eq!(hidden, expected_hidden, "evidence {ev_id}");
        }
        Ok(())
    })?;

    Ok(())
}

#[test]
fn duplicate_or_malformed_content_length_rejects_and_closes_keep_alive() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ledger = Ledger::create(tmp.path().join("cl-smuggle"))?;
    let tok = ledger.pair("reader", &["recall"])?;
    let server = start_full_server(&ledger);
    let port = server.port();

    let smuggled = format!(
        "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {tok}\r\nConnection: close\r\n\r\n"
    );

    let bad_headers: &[(&str, &[u8])] = &[
        (
            "duplicate_identical",
            b"Content-Length: 2\r\nContent-Length: 2\r\n",
        ),
        (
            "duplicate_differing",
            b"Content-Length: 90\r\nContent-Length: 2\r\n",
        ),
        ("signed_plus", b"Content-Length: +2\r\n"),
        ("non_utf8", b"Content-Length: \xff\xfe\r\n"),
    ];

    for path in ["/v1/recall", "/mcp"] {
        for (label, cl_block) in bad_headers {
            let mut stream = TcpStream::connect(("127.0.0.1", port))?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
            stream.set_write_timeout(Some(Duration::from_secs(3)))?;

            let mut wire = Vec::new();
            wire.extend_from_slice(
                format!(
                    "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {tok}\r\nContent-Type: application/json\r\nConnection: keep-alive\r\n"
                )
                .as_bytes(),
            );
            wire.extend_from_slice(cl_block);
            wire.extend_from_slice(b"\r\n{}");
            wire.extend_from_slice(smuggled.as_bytes());
            stream.write_all(&wire)?;

            let mut raw = Vec::new();
            stream.read_to_end(&mut raw)?;
            let text = String::from_utf8_lossy(&raw);
            assert!(
                text.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{path} ({label}): expected 400, got: {text:?}"
            );
            assert!(
                text.contains("Connection: close\r\n"),
                "{path} ({label}): expected Connection: close, got: {text:?}"
            );
            assert!(
                text.contains("\"invalid_request\""),
                "{path} ({label}): expected invalid_request code, got: {text:?}"
            );
            // Server must close the socket immediately after the single 400 response,
            // never parsing or responding to the smuggled GET /v1/health request.
            assert_eq!(
                text.matches("HTTP/1.1 ").count(),
                1,
                "{path} ({label}): smuggled second response detected: {text:?}"
            );
        }
    }

    Ok(())
}

#[test]
fn mcp_http_enforces_scope_gating_for_browse_confirm_and_capture_only_tokens() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ledger = Ledger::create(tmp.path().join("mcp-scope-gate"))?;
    let browse_tok = ledger.pair("browser", &["browse"])?;
    let confirm_tok = ledger.pair("approver", &["confirm"])?;
    let capture_only_tok = ledger.pair("writer-only", &["capture"])?;
    let server = start_full_server(&ledger);
    let port = server.port();

    // Tokens with neither `recall` nor `capture` must be rejected with 403 and
    // never receive an Mcp-Session-Id.
    for (label, tok) in [("browse", &browse_tok), ("confirm", &confirm_tok)] {
        for body in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}),
        ] {
            let resp = json_req(port, "POST", "/mcp", Some(tok), &[], Some(&body));
            assert_eq!(resp.status, 403, "{label}: expected 403");
            assert_eq!(resp.json()["error"]["code"], "permission_denied");
            assert!(
                !resp.headers.contains_key("mcp-session-id"),
                "{label}: must not issue Mcp-Session-Id"
            );
        }
    }

    // A `capture`-only token (without `recall`) may open a session, but sees ONLY
    // the 3 write tools, empty resources/templates, and no `resources` capability.
    let init = json_req(
        port,
        "POST",
        "/mcp",
        Some(&capture_only_tok),
        &[],
        Some(&json!({"jsonrpc": "2.0", "id": 10, "method": "initialize"})),
    );
    assert_eq!(init.status, 200);
    let sid = init.headers["mcp-session-id"].clone();
    assert!(init.json()["result"]["capabilities"]["tools"].is_object());
    assert!(init.json()["result"]["capabilities"]["resources"].is_null());

    let tools_resp = json_req(
        port,
        "POST",
        "/mcp",
        Some(&capture_only_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list"})),
    );
    assert_eq!(tools_resp.status, 200);
    let names: Vec<String> = tools_resp.json()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["remember", "propose_fact", "forget"]);

    let res_list = json_req(
        port,
        "POST",
        "/mcp",
        Some(&capture_only_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({"jsonrpc": "2.0", "id": 12, "method": "resources/list"})),
    );
    assert_eq!(res_list.status, 200);
    assert!(
        res_list.json()["result"]["resources"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let tpl_list = json_req(
        port,
        "POST",
        "/mcp",
        Some(&capture_only_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({"jsonrpc": "2.0", "id": 13, "method": "resources/templates/list"})),
    );
    assert_eq!(tpl_list.status, 200);
    assert!(
        tpl_list.json()["result"]["resourceTemplates"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Calling read tools or reading resources with a `capture`-only token fails cleanly.
    let denied_recall = json_req(
        port,
        "POST",
        "/mcp",
        Some(&capture_only_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {"name": "recall", "arguments": {"query": "anything"}}
        })),
    );
    assert_eq!(denied_recall.status, 200);
    assert_eq!(denied_recall.json()["error"]["code"], -32602);

    let denied_res = json_req(
        port,
        "POST",
        "/mcp",
        Some(&capture_only_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "resources/read",
            "params": {"uri": "evernook://views/memory"}
        })),
    );
    assert_eq!(denied_res.status, 200);
    assert_eq!(denied_res.json()["error"]["code"], -32603);
    assert_eq!(denied_res.json()["error"]["message"], "permission_denied");

    // Write tool `remember` works for the `capture`-only token.
    let ok_write = json_req(
        port,
        "POST",
        "/mcp",
        Some(&capture_only_tok),
        &[("Mcp-Session-Id", &sid)],
        Some(&json!({
            "jsonrpc": "2.0",
            "id": 16,
            "method": "tools/call",
            "params": {"name": "remember", "arguments": {"text": "仅采集通道样例 CAP-201。"}}
        })),
    );
    assert_eq!(ok_write.status, 200);
    assert_eq!(ok_write.json()["result"]["isError"], false);

    Ok(())
}

#[test]
fn oversized_post_delivers_413_reliably_without_tcp_reset() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ledger = Ledger::create(tmp.path().join("oversized-413"))?;
    let tok = ledger.pair("reader", &["recall"])?;
    let server = start_full_server(&ledger);
    let port = server.port();

    // 600 KiB JSON payload exceeds the 512 KiB MAX_REQUEST limit.
    let big_query = "x".repeat(600 * 1024);
    let rest_body = format!(r#"{{"query":"{big_query}"}}"#);
    let mcp_body = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"recall","arguments":{{"query":"{big_query}"}}}}}}"#
    );

    for (path, body, iterations) in [("/v1/recall", &rest_body, 12usize), ("/mcp", &mcp_body, 4)] {
        for iter in 0..iterations {
            let mut stream = TcpStream::connect(("127.0.0.1", port))?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;

            let head = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {tok}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let mut packet = Vec::with_capacity(head.len() + body.len());
            packet.extend_from_slice(head.as_bytes());
            packet.extend_from_slice(body.as_bytes());
            // Write the entire 600 KiB request before reading the response, matching
            // blocking HTTP clients such as Python `http.client`.
            stream.write_all(&packet)?;

            let mut raw = Vec::new();
            stream.read_to_end(&mut raw)?;
            let text = String::from_utf8_lossy(&raw);
            assert!(
                text.starts_with("HTTP/1.1 413 Payload Too Large\r\n"),
                "{path} iter {iter}: expected 413, got {} bytes: {:?}",
                raw.len(),
                &text[..text.len().min(200)]
            );
            assert!(
                text.contains("\"payload_too_large\""),
                "{path} iter {iter}: expected payload_too_large envelope, got: {text:?}"
            );
        }
    }

    Ok(())
}
