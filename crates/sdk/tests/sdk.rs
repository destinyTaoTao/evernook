//! Integration tests covering both `EmbeddedEngine` and `EverNookClient` over loopback REST v1.
use evernook_host::serve;
use evernook_memory::{self as memory, propose};
use evernook_sdk::{
    CatalogDetail, CatalogQuery, CatalogResource, DetailLevel, EmbeddedEngine, EntityQuery,
    EntityTimelineQuery, EverNookClient, EvidenceRequest, FactQuery, ProposalDecisionRequest,
    ReadItemsRequest, RecallRequest, Result, TopicQuery, TurnRequest,
};
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn embedded_engine_roundtrips_capture_recall_disclosure_items_and_proposals() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let engine = EmbeddedEngine::create(tmp.path().join("sdk-embedded"))?;
    let writer = engine.pair("sdk-writer", &["capture"])?;
    let reader = engine.pair("sdk-reader", &["recall"])?;
    let approver = engine.pair("sdk-approver", &["confirm"])?;
    let browser = engine.pair("sdk-browser", &["browse"])?;

    let ev_text = "测试样例编号 SDK-701。";
    let ev = engine.capture_evidence(&writer, &EvidenceRequest::user("s1", "e1", ev_text))?;
    assert!(ev.saved);
    assert_eq!(ev.created, Some(true));

    let fetched = engine.get_evidence(&reader, &ev.id)?;
    assert_eq!(fetched.text, ev_text);

    let turn = engine.capture_turn(
        &writer,
        &TurnRequest::new("s1", "t1", "集合点在松溪亭。", "已记录集合点。"),
    )?;
    assert!(turn.created);

    // Propose a fact, list pending proposals, approve with a signed approval receipt.
    let prop_id = engine.ledger().write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "sdk_code",
                "text": "测试样例编号 SDK-701。",
                "review_required": true,
                "refs": [{"id": ev.id, "start": 0, "end": ev_text.chars().count(), "quote": ev_text}]
            }),
        )
    })?;

    let pending = engine.list_proposals(&approver)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["id"], prop_id);

    let mut approval_req = EvidenceRequest::user("s1", "approve-1", "确认 SDK-701");
    approval_req.proposal = Some(prop_id.clone());
    approval_req.approve = Some(true);
    let approval = engine.capture_evidence(&writer, &approval_req)?;

    let decided = engine.decide_proposal(
        &approver,
        &prop_id,
        &ProposalDecisionRequest {
            approval_id: approval.id,
            accept: true,
        },
    )?;
    assert!(decided.decided);
    assert!(decided.accept);

    // L0 progressive disclosure (`detail=index`) + L2 drilldown (`read_items`).
    let index = engine.recall(
        &reader,
        &RecallRequest::new("SDK-701").detail(DetailLevel::Index),
    )?;
    assert_eq!(index.detail.as_deref(), Some("index"));
    assert_eq!(index.memories.len(), 1);
    assert_eq!(index.memories[0]["id"], prop_id);
    assert!(index.memories[0]["abstract"].is_string());

    let items = engine.read_items(
        &reader,
        &ReadItemsRequest::new([prop_id.as_str()]).include_quotes(true),
    )?;
    assert_eq!(items.items.len(), 1);
    assert_eq!(items.items[0]["text"], "测试样例编号 SDK-701。");
    assert_eq!(items.items[0]["quotes"].as_array().unwrap().len(), 1);

    let map = engine.map(&reader, Some(4096))?;
    assert!(!map.topic_index.is_empty());

    let topic = engine.topic(&reader, &TopicQuery::new("事实资料"))?;
    assert!(!topic.items.is_empty());

    let fact = engine.fact(&reader, &FactQuery::new("sdk_code").include_quotes(true))?;
    assert_eq!(fact.fact.unwrap()["text"], "测试样例编号 SDK-701。");
    assert_eq!(fact.quotes.len(), 1);

    let changes = engine.changes(&browser, None, Some(20))?;
    assert!(!changes.items.is_empty());
    assert!(!changes.next_cursor.is_empty());

    Ok(())
}

#[test]
fn loopback_rest_client_covers_all_typed_endpoints_and_keep_alive() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let engine = EmbeddedEngine::create(tmp.path().join("sdk-rest"))?;
    let writer_tok = engine.pair("client-writer", &["capture"])?;
    let reader_tok = engine.pair("client-reader", &["recall"])?;
    let approver_tok = engine.pair("client-approver", &["confirm"])?;
    let browse_tok = engine.pair("client-browser", &["browse"])?;

    let ledger = engine.ledger().clone();
    let entity_reply = Arc::new(json!({
        "entities": [{
            "id": "ent:0123456789abcdef01234567",
            "canonical": "SDK-802",
            "kind": "code",
            "privacy": 0,
            "aliases": [],
            "mentions": [],
            "edges": []
        }],
        "truncated": false
    }));
    let timeline_reply = Arc::new(json!({
        "entities": [{"id": "ent:0123456789abcdef01234567", "canonical": "SDK-802", "kind": "code", "privacy": 0}],
        "events": [],
        "edges": [],
        "truncated": false
    }));
    let e_rep = Arc::clone(&entity_reply);
    let t_rep = Arc::clone(&timeline_reply);
    let server = serve(engine.ledger(), 0, move |token, op, args| match op {
        "capture" | "capture.turn" | "capture.receipt" | "stream.append" | "stream.read"
        | "pin" | "evidence" => ledger.rpc(token, op, args),
        "entity" => {
            ledger.read(|db| evernook_storage::authorize(db, token, "recall"))?;
            Ok((*e_rep).clone())
        }
        "entity_timeline" => {
            ledger.read(|db| evernook_storage::authorize(db, token, "recall"))?;
            Ok((*t_rep).clone())
        }
        "context" | "read_items" | "fact" | "read_fact" | "read_topic" | "memory_map"
        | "browse" | "proposal.list" | "proposal.decide" => memory::rpc(&ledger, token, op, args),
        _ => Err("unknown_operation".into()),
    })?;

    let writer = EverNookClient::new(server.port(), &writer_tok)?;
    let reader = EverNookClient::new(server.port(), &reader_tok)?;
    let approver = EverNookClient::new(server.port(), &approver_tok)?;
    let browser = EverNookClient::new(server.port(), &browse_tok)?;

    // Health + OpenAPI check.
    let health = reader.health()?;
    assert_eq!(health.status, "ok");
    assert_eq!(health.entry, "client-reader");
    assert_eq!(health.scopes, vec!["recall"]);

    let spec: Value = reader.openapi()?;
    assert_eq!(spec["openapi"], "3.1.0");
    assert!(spec["paths"]["/v1/items"]["post"].is_object());
    assert!(
        spec["paths"]["/v1/items"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["properties"]["as_of"]
            .is_object()
    );
    assert!(spec["paths"]["/v1/entities/{entity}"]["get"].is_object());
    assert!(spec["paths"]["/v1/entities/{entity}/timeline"]["get"].is_object());

    // Capture evidence & turn over REST.
    let ev_text = "演示设备编号是 SDK-802。";
    let ev = writer.capture_evidence(&EvidenceRequest::user("rs1", "e1", ev_text))?;
    assert!(ev.saved);
    let turn = writer.capture_turn(&TurnRequest::new(
        "rs1",
        "t1",
        "记录 SDK-802。",
        "已记下 SDK-802。",
    ))?;
    assert!(turn.created);

    // Scope isolation: reader cannot write.
    assert_eq!(
        reader
            .capture_evidence(&EvidenceRequest::user("rs1", "denied", "nope"))
            .unwrap_err()
            .0,
        "permission_denied"
    );

    let fetched = reader.get_evidence(&ev.id)?;
    assert_eq!(fetched.text, ev_text);

    // Propose & confirm through typed SDK.
    let prop_id = engine.ledger().write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "device_sdk_802",
                "text": "演示设备编号是 SDK-802。",
                "review_required": true,
                "refs": [{"id": ev.id, "start": 0, "end": ev_text.chars().count(), "quote": ev_text}]
            }),
        )
    })?;
    let pending = approver.list_proposals()?;
    assert_eq!(pending.len(), 1);

    let mut approval_req = EvidenceRequest::user("rs1", "approve-802", "确认 SDK-802");
    approval_req.proposal = Some(prop_id.clone());
    approval_req.approve = Some(true);
    let approval = writer.capture_evidence(&approval_req)?;
    let decision = approver.decide_proposal(
        &prop_id,
        &ProposalDecisionRequest {
            approval_id: approval.id,
            accept: true,
        },
    )?;
    assert!(decision.decided);

    // Recall (index -> L2 items), map, topic, fact, entity, entity_timeline, changes.
    let index = reader.recall(&RecallRequest::new("SDK-802").detail(DetailLevel::Index))?;
    assert_eq!(index.memories.len(), 1);
    let mem_id = index.memories[0]["id"].as_str().unwrap().to_owned();

    let items = reader.read_items(&ReadItemsRequest::new([mem_id]).include_quotes(true))?;
    assert_eq!(items.items.len(), 1);
    assert_eq!(items.items[0]["text"], "演示设备编号是 SDK-802。");

    let map = reader.map(Some(4096))?;
    assert!(!map.topic_index.is_empty());

    let topic = reader.topic(&TopicQuery::new("事实资料"))?;
    assert!(!topic.items.is_empty());

    let fact = reader.fact(&FactQuery::new("device_sdk_802").include_quotes(true))?;
    assert_eq!(fact.fact.unwrap()["text"], "演示设备编号是 SDK-802。");

    let ent = reader.entity(&EntityQuery::new("SDK-802"))?;
    assert_eq!(ent.entities[0]["canonical"], "SDK-802");

    let timeline =
        reader.entity_timeline(&EntityTimelineQuery::new("ent:0123456789abcdef01234567"))?;
    assert_eq!(timeline.entities[0]["id"], "ent:0123456789abcdef01234567");

    let changes = browser.changes(None, Some(10))?;
    assert!(!changes.items.is_empty());

    Ok(())
}

#[test]
fn remote_rerank_requires_a_single_explicit_sdk_call() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let engine = EmbeddedEngine::create(tmp.path().join("sdk-rerank"))?;
    let token = engine.pair("reader", &["recall"])?;
    let server = serve(engine.ledger(), 0, |_, op, args| {
        assert_eq!(op, "context");
        Ok(json!({"retrieval": if args["remote_rerank"] == true {"opt_in"} else {"local"}}))
    })?;
    let client = EverNookClient::new(server.port(), &token)?;
    let mut req = RecallRequest::new("synthetic");
    req.remote_embedding = Some(true);
    assert_eq!(client.recall(&req)?.retrieval, "local");
    assert_eq!(client.recall_with_remote_rerank(&req)?.retrieval, "opt_in");
    assert_eq!(client.recall(&req)?.retrieval, "local");
    req.egress = Some(false);
    assert_eq!(
        client.recall_with_remote_rerank(&req).unwrap_err().0,
        "invalid_remote_rerank"
    );
    Ok(())
}

#[test]
fn catalog_resumes_pruned_feed_without_skipping_concurrent_changes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let engine = EmbeddedEngine::create(tmp.path().join("sdk-rescan"))?;
    let token = engine.pair("browser", &["browse"])?;
    let reader = engine.pair("reader", &["recall"])?;
    let writer = engine.pair("writer", &["capture"])?;
    let save = |id: &str| engine.capture_evidence(&writer, &EvidenceRequest::user("s", id, id));
    let ledger = engine.ledger().clone();
    let server = serve(engine.ledger(), 0, move |token, op, args| {
        memory::rpc(&ledger, token, op, args)
    })?;
    let client = EverNookClient::new(server.port(), &token)?;
    let stale = client.changes(None, None)?.next_cursor;
    save("alpha")?;
    save("beta")?;
    engine.owner_note("private note", "private")?;
    assert!(engine.ledger().prune_catalog_changes(1)? > 0);
    for cursor in [None, Some(stale.as_str())] {
        assert_eq!(
            client.changes(cursor, None).unwrap_err().0,
            "invalid_cursor"
        );
    }
    let mut query = CatalogQuery::new(CatalogResource::Evidence);
    query.limit = Some(1);
    assert_eq!(
        EverNookClient::new(server.port(), &reader)?
            .catalog(&query)
            .unwrap_err()
            .0,
        "permission_denied"
    );
    let first = client.catalog(&query)?;
    assert_eq!(first.total, 2);
    assert_eq!(first.items.len(), 1);
    assert!(first.next_cursor.is_some());
    assert_eq!(engine.catalog(&token, &query)?.checkpoint, first.checkpoint);
    let concurrent = save("gamma")?;
    query.cursor = first.next_cursor;
    let second = client.catalog(&query)?;
    assert!(second.next_cursor.is_none());
    assert_eq!(second.items.len(), 1);
    assert_ne!(second.items[0]["id"], first.items[0]["id"]);
    let delta = client.changes(Some(&first.checkpoint), None)?;
    assert!(delta.items.iter().any(|item| item["id"] == concurrent.id));
    let detail = CatalogDetail::EvidenceDetail { id: concurrent.id };
    assert_eq!(client.catalog_detail(&detail)?["text"], "gamma");
    assert_eq!(engine.catalog_detail(&token, &detail)?["text"], "gamma");
    Ok(())
}

#[test]
fn client_rejects_header_injection_and_malformed_tokens() {
    assert_eq!(
        EverNookClient::new(0, "valid_token").err().unwrap().0,
        "invalid_port"
    );
    let long_token = "a".repeat(129);
    for bad in [
        "",
        "tok\r\nX-Injected: 1",
        "tok\nnewline",
        "tok\rcr",
        "tok space",
        "tok\ttab",
        "tok\x7fdel",
        "非ASCII",
        long_token.as_str(),
    ] {
        assert_eq!(
            EverNookClient::new(12345, bad).err().unwrap().0,
            "invalid_token",
            "expected rejection for token {bad:?}"
        );
    }
    assert!(EverNookClient::new(12345, "Valid_Token-0123456789").is_ok());
}

#[test]
fn client_rejects_oversized_response_headers_and_ambiguous_framing() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };

    let cases: Vec<Vec<u8>> = vec![
        // 1. Oversized status line with no newline (> 16 KiB).
        [b"HTTP/1.1 200 ".as_slice(), &vec![b'A'; 32 * 1024]].concat(),
        // 2. Oversized header line (> 16 KiB).
        [
            b"HTTP/1.1 200 OK\r\nX-Big: ".as_slice(),
            &vec![b'B'; 20 * 1024],
            b"\r\nContent-Length: 2\r\n\r\n{}",
        ]
        .concat(),
        // 3. Duplicate Content-Length headers.
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
            .to_vec(),
        // 4. Unsupported Transfer-Encoding header.
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n"
            .to_vec(),
    ];

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected = cases.len();
    let server = thread::spawn(move || {
        for payload in cases {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf);
            let _ = stream.write_all(&payload);
        }
    });

    let client = EverNookClient::new(port, "synthetic_token_01")
        .unwrap()
        .with_timeout(Duration::from_secs(2));
    for idx in 0..expected {
        let err = client.health().unwrap_err();
        assert_eq!(err.0, "invalid_response", "case #{idx} got {err:?}");
    }
    server.join().unwrap();
}

#[test]
fn recall_as_of_roundtrips_through_embedded_and_rest_clients() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let engine = EmbeddedEngine::create(tmp.path().join("sdk-as-of"))?;
    let writer = engine.pair("writer", &["capture"])?;
    let reader_tok = engine.pair("reader", &["recall"])?;

    let old_text = "实验室门禁编号是 LAB-101。";
    let old_ev = engine.capture_evidence(&writer, &EvidenceRequest::user("s1", "old", old_text))?;
    let old_id = engine.ledger().write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "lab_badge",
                "text": old_text,
                "valid_at": "2025-01-01T00:00:00Z",
                "refs": [{"id": old_ev.id, "start": 0, "end": old_text.chars().count(), "quote": old_text}]
            }),
        )
    })?;
    memory::owner(
        engine.ledger(),
        "owner_decide",
        &json!({"id": old_id, "accept": true}),
    )?;

    let new_text = "实验室门禁编号改成了 LAB-202。";
    let new_ev = engine.capture_evidence(&writer, &EvidenceRequest::user("s1", "new", new_text))?;
    let new_id = engine.ledger().write(|db| {
        propose(
            db,
            &json!({
                "kind": "fact",
                "slot": "lab_badge",
                "action": "change",
                "target": old_id,
                "text": new_text,
                "valid_at": "2025-06-01T00:00:00Z",
                "refs": [{"id": new_ev.id, "start": 0, "end": new_text.chars().count(), "quote": new_text}]
            }),
        )
    })?;
    memory::owner(
        engine.ledger(),
        "owner_decide",
        &json!({"id": new_id, "accept": true}),
    )?;

    let ledger = engine.ledger().clone();
    let server = serve(engine.ledger(), 0, move |token, op, args| {
        memory::rpc(&ledger, token, op, args)
    })?;
    let client = EverNookClient::new(server.port(), &reader_tok)?;

    let point = "2025-03-01T00:00:00Z";
    let expected_ts = evernook_storage::timestamp(point)?;
    let req = RecallRequest::new("门禁编号").as_of(point);

    let embedded_hist = engine.recall(&reader_tok, &req)?;
    assert_eq!(embedded_hist.as_of.as_deref(), Some(expected_ts.as_str()));
    assert!(embedded_hist.memories.iter().any(|m| m["id"] == old_id));

    let rest_hist = client.recall(&req)?;
    assert_eq!(rest_hist.as_of.as_deref(), Some(expected_ts.as_str()));
    assert!(rest_hist.memories.iter().any(|m| m["id"] == old_id));

    let index = client.recall(&req.detail(DetailLevel::Index))?;
    let item = &index.memories[0];
    assert_eq!(item["id"], old_id);
    let as_of = index.as_of.as_deref().unwrap();
    let items =
        ReadItemsRequest::new([item["id"].as_str().unwrap(), new_id.as_str()]).include_quotes(true);
    for batch in [
        engine.read_items_at(&reader_tok, &items, as_of)?,
        client.read_items_at(&items, as_of)?,
    ] {
        assert!(!batch.truncated);
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0]["id"], old_id);
        assert_eq!(batch.items[0]["quotes"][0]["text"], old_text);
    }
    for batch in [
        engine.read_items(&reader_tok, &items)?,
        client.read_items(&items)?,
    ] {
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0]["id"], new_id);
    }

    let current = client.recall(&RecallRequest::new("门禁编号"))?;
    assert_eq!(current.as_of, None);
    assert!(current.memories.iter().any(|m| m["id"] == new_id));

    Ok(())
}
