use crate::{Client, serve_stdio};
use serde_json::{Value, json};

fn exchange(client: &Client, frames: Vec<Value>) -> Vec<Value> {
    let mut input = Vec::new();
    for message in frames {
        serde_json::to_writer(&mut input, &message).unwrap();
        input.push(b'\n');
    }
    let mut output = Vec::new();
    serve_stdio(client, true, true, input.as_slice(), &mut output).unwrap();
    serde_json::Deserializer::from_slice(&output)
        .into_iter::<Value>()
        .map(|item| item.unwrap())
        .collect()
}

#[test]
fn stdio_lists_only_read_tools_without_querying_the_ledger() {
    let client = Client::new(1, "synthetic-reader").unwrap();
    let replies = exchange(
        &client,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":"tools","method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"capture","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"recall","arguments":{"query":"fixture","egress":false}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"server/discover"}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}),
        ],
    );
    assert_eq!(replies.len(), 6);
    assert_eq!(replies[5]["result"]["cacheScope"], "private");
    assert_eq!(replies[5]["result"]["ttlMs"], 0);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(replies[1]["id"], "tools");
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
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
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true
                && t["annotations"]["destructiveHint"] == false
                && t["inputSchema"]["properties"].get("egress").is_none())
    );
    assert_eq!(
        tools[0]["inputSchema"]["properties"]["topic"]["examples"],
        json!(evernook_memory::TOPICS)
    );
    assert!(tools[4]["inputSchema"]["properties"]["as_of"].is_object());
    assert_eq!(replies[2]["error"]["code"], -32602);
    assert_eq!(replies[3]["result"]["isError"], true);
    assert_eq!(
        replies[4]["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    // Bilingual descriptions must carry both English and Chinese guidance.
    assert!(tools[0]["description"].as_str().unwrap().contains("Recall"));
    assert!(
        tools[0]["description"]
            .as_str()
            .unwrap()
            .contains("按问题召回")
    );
    // Stdio exposes read-only resources list without querying the ledger.
    let res = exchange(
        &client,
        vec![
            json!({"jsonrpc":"2.0","id":"r1","method":"resources/list"}),
            json!({"jsonrpc":"2.0","id":"r2","method":"resources/templates/list"}),
            json!({"jsonrpc":"2.0","id":"w1","method":"tools/call","params":{"name":"remember","arguments":{"text":"denied"}}}),
        ],
    );
    let uris: Vec<&str> = res[0]["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    assert!(uris.contains(&"evernook://views/soul"));
    assert!(uris.contains(&"evernook://views/user"));
    assert!(uris.contains(&"evernook://views/active"));
    assert!(uris.contains(&"evernook://views/memory"));
    assert_eq!(
        res[1]["result"]["resourceTemplates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(res[2]["error"]["code"], -32602);
}

#[test]
fn stdio_without_matched_profiles_exposes_read_items_and_entity_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = evernook_storage::Ledger::create(tmp.path().join("stdio-ext")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let server = crate::serve(&ledger, 0, |_, op, args| match op {
        "read_items" => {
            assert_eq!(args["egress"], true);
            if args["ids"][0] == "m2" {
                assert_eq!(args["as_of"], "2024-02-01T00:00:00Z");
            } else {
                assert!(args.get("as_of").is_none());
            }
            Ok(json!({"items": [{"id": args["ids"][0], "text": "合成条目"}], "truncated": false}))
        }
        "entity" => {
            assert_eq!(args["egress"], true);
            Ok(json!({"entities": [{"id": "ent:111111111111111111111111", "canonical": args["name"]}], "truncated": false}))
        }
        "entity_timeline" => {
            assert_eq!(args["egress"], true);
            Ok(json!({"entities": [], "events": [], "edges": [], "truncated": false}))
        }
        _ => Err("unknown_operation".into()),
    })
    .unwrap();
    let client = Client::new(server.port(), &token).unwrap();
    let mut input = Vec::new();
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"read_items","arguments":{"ids":["m1"]}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"entity","arguments":{"name":"PRJ-402"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"entity","arguments":{"name":"PRJ-402","timeline":true}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"read_items","arguments":{"ids":["m2"],"as_of":"2024-02-01T00:00:00Z"}}}),
    ] {
        serde_json::to_writer(&mut input, &msg).unwrap();
        input.push(b'\n');
    }
    let mut output = Vec::new();
    serve_stdio(&client, false, false, input.as_slice(), &mut output).unwrap();
    let replies: Vec<Value> = serde_json::Deserializer::from_slice(&output)
        .into_iter::<Value>()
        .map(|r| r.unwrap())
        .collect();
    let names: Vec<&str> = replies[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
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
        replies[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    assert_eq!(
        replies[1]["result"]["structuredContent"]["items"][0]["id"],
        "m1"
    );
    assert_eq!(
        replies[2]["result"]["structuredContent"]["entities"][0]["canonical"],
        "PRJ-402"
    );
    assert_eq!(replies[3]["result"]["isError"], false);
    assert_eq!(
        replies[4]["result"]["structuredContent"]["items"][0]["id"],
        "m2"
    );
}

fn call(name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}})
}

#[test]
fn scope_and_empty_receipts_never_echo_the_invalid_topic_or_broaden_access() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = evernook_storage::Ledger::create(tmp.path().join("fixture")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let server = crate::serve(&ledger, 0, |_, op, args| {
        assert_eq!(op, "context");
        assert_eq!(args["egress"], true);
        assert_eq!(args["matched_profiles"], true);
        assert!(args.get("format").is_none());
        if args["topic"].is_string() {
            return Err("invalid_topic".into());
        }
        Ok(
            json!({"soul":[],"user":[],"active":[],"care":[],"memories":[],"evidence":[],
            "truncated":args["query"]=="limited"}),
        )
    })
    .unwrap();
    let client = Client::new(server.port(), &token).unwrap();
    let results = exchange(
        &client,
        vec![
            call("recall", json!({"query":"empty"})),
            call("recall", json!({"query":"limited","format":"markdown"})),
            call(
                "recall",
                json!({"query":"scope-fixture","topic":"hidden-fixture","format":"markdown","budget":512}),
            ),
            call("recall", json!({"query":"scope-fixture","topic":42})),
            call(
                "recall",
                json!({"query":"scope-fixture","remote_rerank":true}),
            ),
        ],
    );
    let empty = &results[0]["result"]["structuredContent"];
    assert_eq!(
        empty,
        &json!({"empty_reason":"no_visible_results","exhausted":true})
    );
    let limited = &results[1]["result"]["structuredContent"];
    assert_eq!(limited["exhausted"], false);
    assert_eq!(limited["truncated"], true);
    assert_eq!(limited["empty_reason"], "result_limited");
    let invalid = &results[2]["result"]["structuredContent"];
    assert_eq!(invalid["empty_reason"], "invalid_topic");
    assert!(!results[2].to_string().contains("-fixture"));
    assert!(invalid.to_string().len() <= 512);
    assert_eq!(results[3]["result"]["isError"], true);
    assert_eq!(results[4]["result"]["isError"], true);
}

#[test]
fn disclosure_and_historical_receipts_keep_scope_and_never_assert_a_current_item() {
    let tmp = tempfile::tempdir().unwrap();
    let book = evernook_storage::Ledger::create(tmp.path().join("fixture")).unwrap();
    let token = book.pair("reader", &["recall"]).unwrap();
    let server = crate::serve(&book, 0, |_, _, args| {
        let mut row = json!({"kind":"fact", "id":"visible-id", "text":"入口在南门",
            "sources":[{"id":"e1"}], "fact_key":"fact:11111111111111111111111111111111"});
        if args["detail"] == "index" {
            row.as_object_mut().unwrap().remove("text");
            row["abstract"] = json!("南门索引");
        }
        let mut bundle = json!({"memories":[row], "truncated":false});
        for field in ["detail", "as_of"] {
            if args[field].is_string() {
                bundle[field] = args[field].clone();
            }
        }
        if args["query"] == "none" {
            bundle["memories"] = json!([]);
        }
        if args["query"] == "long" {
            bundle["memories"][0]["text"] = json!("长".repeat(256));
        }
        Ok(bundle)
    })
    .unwrap();
    let client = Client::new(server.port(), &token).unwrap();
    let at = "2025-01-01T00:00:00Z";
    let frames = exchange(
        &client,
        vec![
            call("recall", json!({"query":"入口","as_of":at})),
            call(
                "recall",
                json!({"query":"入口","as_of":at,"format":"markdown"}),
            ),
            call(
                "recall",
                json!({"query":"入口","detail":"index","format":"markdown"}),
            ),
            call("recall", json!({"query":"入口","detail":"summary"})),
            call("recall", json!({"query":"none","detail":"index"})),
            call(
                "recall",
                json!({"query":"long","detail":"summary","format":"markdown","budget":512}),
            ),
        ],
    );
    let receipts: Vec<_> = frames
        .iter()
        .map(|frame| &frame["result"]["structuredContent"])
        .collect();
    for receipt in &receipts {
        assert!(!receipt.is_null());
        assert!(receipt.get("current_item").is_none());
        assert!(receipt.get("previous_check").is_none());
    }
    for receipt in &receipts[..2] {
        assert_eq!(receipt["as_of"], at);
    }
    assert!(receipts[1]["markdown"].as_str().unwrap().contains(at));
    let markdown = receipts[2]["markdown"].as_str().unwrap();
    assert!(markdown.contains("visible-id") && markdown.contains("南门索引"));
    assert!(!markdown.contains("入口在南门"));
    assert_eq!(
        receipts[2]["fact_keys"],
        json!(["fact:11111111111111111111111111111111"])
    );
    assert_eq!(receipts[3]["memories"][0]["id"], "visible-id");
    assert_eq!(receipts[4]["exhausted"], true);
    assert_eq!(receipts[4]["empty_reason"], "no_visible_results");
    assert_eq!(receipts[5]["truncated"], true);
    assert!(receipts[5].get("fact_keys").is_none());
}

#[test]
fn location_filter_limits_visible_keys_without_discarding_pinned_or_shared_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = evernook_storage::Ledger::create(tmp.path().join("fixture")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let server = crate::serve(&ledger,0,|_,_,args| {
        let wanted = "松岛读书会的地点是月影堂。";
        let other = "交接手稿的地点是远帆楼。";
        let mut bundle=json!({"soul":[],"user":[],"active":[],"care":[],"memories":[
            {"id":"a","kind":"fact","action":"assert","text":wanted,"fact_key":"fact:11111111111111111111111111111111","sources":[{"id":"doc1"}]},
            {"id":"b","kind":"fact","action":"assert","text":other,"fact_key":"fact:22222222222222222222222222222222","sources":[{"id":"doc2"}]}],
            "evidence":[{"id":"doc1","role":"user","text":wanted,"pinned":false},
                        {"id":"doc2","role":"user","text":other,"pinned":args["deep"]==true}],
            "truncated":false});
        if args["query"]=="读书会 地点" {
            bundle["active"]=json!([{"kind":"active","action":"assert","text":"共享依据","sources":[{"id":"doc2"}]}]);
        }
        Ok(bundle)
    }).unwrap();
    let client = Client::new(server.port(), &token).unwrap();
    let results = exchange(
        &client,
        vec![
            call("recall", json!({"query":"松岛读书会的地点"})),
            call(
                "recall",
                json!({"query":"松岛读书会 地点","format":"markdown"}),
            ),
            call(
                "recall",
                json!({"query":"松岛读书会 地点","topic":"事实资料"}),
            ),
            call("recall", json!({"query":"松岛读书会 地点","deep":true})),
            call("recall", json!({"query":"读书会 地点"})),
            call("recall", json!({"query":"松岛读书会和交接手稿的地点"})),
        ],
    );
    for receipt in &results[..2] {
        let body = &receipt["result"]["structuredContent"];
        assert_eq!(
            body["fact_keys"],
            json!(["fact:11111111111111111111111111111111"])
        );
        assert_eq!(
            body["current_item"],
            json!({"kind":"fact","text":"松岛读书会的地点是月影堂。"})
        );
        assert!(!receipt.to_string().contains("远帆楼"));
        assert!(
            !receipt["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("current_item")
        );
    }
    for receipt in &results[2..] {
        assert!(receipt.to_string().contains("远帆楼"));
        assert!(
            receipt["result"]["structuredContent"]
                .get("current_item")
                .is_none()
        );
    }
}

#[test]
fn only_untruncated_previous_facts_with_one_to_one_visible_quotes_issue_history() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = evernook_storage::Ledger::create(tmp.path().join("fixture")).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let server = crate::serve(&ledger,0,|_,op,args| {
        assert_eq!(op,"read_fact");
        assert_eq!(args["egress"],true);
        let mut payload=json!({"fact":{"kind":"fact","text":"旧地点","action":"assert","fact_key":"fact:22222222222222222222222222222222",
            "sources":[{"id":"r","start":2,"end":5}]},"quotes":[{"id":"r","start":2,"end":5,"role":"user","text":"旧地点","occurred_at":"2026-01-01T00:00:00.123456+00:00"}],
            "truncated":false});
        match args["budget"].as_u64() {
            Some(513) => payload["truncated"]=json!(true),
            Some(514) => payload["quotes"][0]["start"]=json!(3),
            Some(515) => payload["fact"]["text"]=json!("大".repeat(250)),
            Some(516) => payload["quotes"]=json!([payload["quotes"][0],payload["quotes"][0]]),
            _ => {},
        }
        Ok(payload)
    }).unwrap();
    let client = Client::new(server.port(), &token).unwrap();
    let slot = "fact:11111111111111111111111111111111";
    let requests = (512..517)
        .map(|budget| {
            call(
                "read_fact",
                json!({"slot":slot,"budget":budget,"include_quotes":true,"previous":true}),
            )
        })
        .chain([
            call("read_fact", json!({"slot":slot,"include_quotes":true})),
            call("read_fact", json!({"slot":slot,"previous":true})),
            call(
                "read_fact",
                json!({"slot":"arbitrary","previous":true,"include_quotes":true}),
            ),
        ])
        .collect();
    let replies = exchange(&client, requests);
    assert_eq!(
        replies[0]["result"]["structuredContent"],
        json!({"history":{"slot":slot,
        "fact_key":"fact:22222222222222222222222222222222","text":"旧地点","quotes":[{"id":"r","start":2,"end":5,"role":"user","text":"旧地点"}]}})
    );
    for item in &replies[1..] {
        assert_eq!(item["result"]["isError"], false);
        assert!(item["result"].get("structuredContent").is_none());
    }
}

#[test]
fn entity_accepts_advertised_schema_defaults_and_rejects_non_default_timeline_args() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = evernook_storage::Ledger::create(tmp.path().join("entity-defaults")).unwrap();
    let writer = ledger.pair("writer", &["capture"]).unwrap();
    let token = ledger.pair("reader", &["recall"]).unwrap();
    let text = "项目编号 PRJ-402 位于松风楼。";
    let ev = ledger
        .capture(
            &writer,
            &json!({"session":"s","source":"e1","role":"user","text":text}),
        )
        .unwrap();
    let mid = ledger
        .write(|db| {
            evernook_memory::propose(
                db,
                &json!({
                    "kind":"fact",
                    "slot":"project_code",
                    "text":text,
                    "valid_at":"2025-01-01T00:00:00Z",
                    "refs":[{"id":ev["id"],"start":0,"end":text.chars().count(),"quote":text}]
                }),
            )
        })
        .unwrap();
    evernook_memory::owner(&ledger, "owner_decide", &json!({"id":mid,"accept":true})).unwrap();

    // Route straight into real `evernook_memory::rpc` so strict field validation in
    // `read_entity_in` and `entity_timeline_in` is exercised end to end.
    let book = ledger.clone();
    let server = crate::serve(&ledger, 0, move |tok, op, args| {
        if op == "entity" {
            assert!(args.get("timeline").is_none());
            assert!(args.get("valid_at").is_none());
            assert!(args.get("known_at").is_none());
            assert!(args.get("include_historical").is_none());
        }
        evernook_memory::rpc(&book, tok, op, args)
    })
    .unwrap();
    let client = Client::new(server.port(), &token).unwrap();
    let replies = exchange(
        &client,
        vec![
            // Exact materialized schema defaults from `tools/list`.
            call(
                "entity",
                json!({
                    "name": "PRJ-402",
                    "timeline": false,
                    "valid_at": null,
                    "known_at": null,
                    "include_historical": true
                }),
            ),
            // All nullable/default properties materialized.
            call(
                "entity",
                json!({
                    "name": "PRJ-402",
                    "id": null,
                    "kind": null,
                    "timeline": false,
                    "valid_at": null,
                    "known_at": null,
                    "include_historical": true,
                    "budget": 8192
                }),
            ),
            // Timeline mode accepts explicit non-default timeline arguments.
            call(
                "entity",
                json!({
                    "name": "PRJ-402",
                    "timeline": true,
                    "valid_at": "2026-01-01T00:00:00Z",
                    "known_at": evernook_storage::now(),
                    "include_historical": false
                }),
            ),
            // Non-null `valid_at` with `timeline: false` must still be rejected.
            call(
                "entity",
                json!({
                    "name": "PRJ-402",
                    "timeline": false,
                    "valid_at": "2026-01-01T00:00:00Z"
                }),
            ),
            // Non-null `known_at` with `timeline: false` must still be rejected.
            call(
                "entity",
                json!({
                    "name": "PRJ-402",
                    "timeline": false,
                    "known_at": "2026-01-01T00:00:00Z"
                }),
            ),
            // `include_historical: false` without `timeline: true` must still be rejected.
            call(
                "entity",
                json!({
                    "name": "PRJ-402",
                    "timeline": false,
                    "include_historical": false
                }),
            ),
        ],
    );
    for (idx, ok) in replies[..2].iter().enumerate() {
        assert_eq!(ok["result"]["isError"], false, "default call #{idx}: {ok}");
        assert_eq!(
            ok["result"]["structuredContent"]["entities"][0]["canonical"],
            "prj-402"
        );
    }
    assert_eq!(replies[2]["result"]["isError"], false);
    assert_eq!(
        replies[2]["result"]["structuredContent"]["entities"][0]["canonical"],
        "prj-402"
    );
    for (idx, err) in replies[3..].iter().enumerate() {
        assert_eq!(err["result"]["isError"], true, "invalid call #{idx}: {err}");
        assert_eq!(err["result"]["content"][0]["text"], "invalid_arguments");
    }
}
