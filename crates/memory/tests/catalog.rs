mod common;
use common::Fixture;
use evernook_memory::rpc;
use evernook_storage::Result;
use serde_json::{Value, json};

struct View {
    f: Fixture,
    browse: String,
}

impl View {
    fn new() -> Self {
        let f = Fixture::create();
        let browse = f.ledger.pair("viewer", &["browse"]).unwrap();
        Self { f, browse }
    }
    fn read(&self, resource: &str, mut data: Value) -> Result<Value> {
        data["resource"] = json!(resource);
        rpc(&self.f.ledger, &self.browse, "browse", &data)
    }
}

#[test]
fn session_and_evidence_pagination_use_stable_keys_and_filter_before_counting() {
    let v = View::new();
    let f = &v.f;
    let text = format!("{}AR_%🧭纸张{}", "语".repeat(720), "文".repeat(50));
    let key = f.capture(&text);
    f.ledger
        .capture(
            &f.writer,
            &json!({"session":"s","branch":"other","source":"x","role":"assistant","text":"arX9"}),
        )
        .unwrap();
    let private = f
        .owner("note", json!({"text":"私密原话","privacy":"private"}))
        .unwrap();
    let fact = f.adopt("fact", "gate", "门在东侧", json!({}));
    let receipt = v.read("memory_detail", json!({"id":fact})).unwrap()["approval_id"].clone();
    let first = v.read("sessions", json!({"limit":1})).unwrap();
    assert_eq!(first["total"], 2);
    assert_eq!(first["items"][0]["branch"], "main");
    assert!(first["checkpoint"].is_string());
    let second = v
        .read("sessions", json!({"cursor":first["next_cursor"],"limit":1}))
        .unwrap();
    assert_eq!(second["items"][0]["branch"], "other");
    assert!(second["next_cursor"].is_null());
    let found = v
        .read(
            "evidence",
            json!({"search":"ar_%🧭","entry":"fixture-writer","session":"s"}),
        )
        .unwrap();
    assert_eq!(found["total"], 1);
    let item = &found["items"][0];
    assert_eq!(item["id"], key);
    assert_eq!(item["match_start"], 720);
    assert_eq!(item["match_end"], 725);
    assert_eq!(item["text"].as_str().unwrap().chars().count(), 600);
    assert_eq!(item["clipped"], true);
    assert_eq!(
        v.read("evidence_detail", json!({"id":key})).unwrap()["text"],
        text
    );
    let exact = v
        .read(
            "evidence",
            json!({"since":item["recorded_at"],"until":item["recorded_at"]}),
        )
        .unwrap();
    assert_eq!(exact["items"][0]["id"], key);
    for id in [receipt, private["id"].clone(), json!("absent")] {
        assert_eq!(
            v.read("evidence_detail", json!({"id":id})).unwrap_err().0,
            "item_unavailable"
        );
        assert_eq!(
            v.read("related", json!({"id":id})).unwrap_err().0,
            "item_unavailable"
        );
    }
    let local = f.owner("originals", json!({"search":"私密"})).unwrap();
    assert_eq!(local["total"], 1);
    assert_eq!(
        f.owner("original", json!({"id":private["id"]})).unwrap()["text"],
        "私密原话"
    );
    f.ledger.hide(key.as_str().unwrap(), false).unwrap();
    assert_eq!(
        v.read("evidence", json!({"search":"ar_%🧭"})).unwrap()["total"],
        0
    );
}

#[test]
fn malformed_catalog_requests_and_unauthorized_tokens_fail_closed() {
    let v = View::new();
    for (resource, args, error) in [
        ("unknown", json!({}), "invalid_arguments"),
        ("memories", json!({"state":[]}), "invalid_arguments"),
        ("memories", json!({"kind":{}}), "invalid_arguments"),
        ("memory_detail", json!({}), "invalid_arguments"),
        ("sessions", json!({"cursor":"%%%"}), "invalid_cursor"),
        ("sessions", json!({"cursor":[]} ), "invalid_cursor"),
        ("evidence", json!({"limit":true}), "invalid_limit"),
        ("evidence", json!({"session":"中文"}), "invalid_identifier"),
        ("evidence", json!({"since":null}), "invalid_timestamp"),
        ("evidence", json!({"day":"2025-02-29"}), "invalid_timestamp"),
        ("memories", json!({"day":"2025-02-28"}), "invalid_arguments"),
        ("memorIes", json!({"search":"s"}), "invalid_arguments"),
        (
            "evidence",
            json!({"since":"2025-01-02T00:00:00Z","until":"2025-01-01T00:00:00Z"}),
            "invalid_time_range",
        ),
        (
            "evidence",
            json!({"day":"2025-02-01","until":"2025-03-01T00:00:00Z"}),
            "invalid_arguments",
        ),
        (
            "evidence",
            json!({"search":"测".repeat(121)}),
            "invalid_text",
        ),
        ("sessions", json!({"ceiling":1}), "invalid_arguments"),
        ("runs", json!({}), "permission_denied"),
    ] {
        assert_eq!(v.read(resource, args).unwrap_err().0, error);
    }
    assert!(
        v.f.recall("browse", json!({"resource":"sessions"}))
            .is_err()
    );
    assert!(rpc(&v.f.ledger, &v.browse, "context", &json!({"query":""})).is_err());
}

#[test]
fn current_totals_literal_search_and_version_cursors_stay_stable_under_writes() {
    let v = View::new();
    let f = &v.f;
    let body = format!("{}B_%🧭材料", "纸".repeat(630));
    let first = f.adopt(
        "fact",
        "gate",
        &body,
        json!({"valid_at":"2024-01-02T00:00:00Z"}),
    );
    let second = f.adopt(
        "fact",
        "gate",
        "改在北门",
        json!({"action":"change","target":first,"valid_at":"2024-02-02T00:00:00Z"}),
    );
    f.adopt("episode", "other", "独立记录", json!({}));
    let all = v.read("distribution", json!({})).unwrap();
    assert_eq!(all["total"], 2);
    assert_eq!(all["counts"]["fact"], 1);
    assert_eq!(all["counts"]["user"], 0);
    let old = v
        .read(
            "memories",
            json!({"state":"historical","kind":"fact","search":"b_%🧭"}),
        )
        .unwrap();
    assert_eq!(old["items"][0]["id"], first);
    assert_eq!(old["items"][0]["match_start"], 630);
    assert_eq!(old["items"][0]["match_end"], 634);
    let page = v
        .read("fact_versions", json!({"slot":"gate","limit":1}))
        .unwrap();
    assert_eq!(page["items"][0]["id"], second);
    assert_eq!(page["total"], 2);
    f.adopt(
        "fact",
        "gate",
        "改在南门",
        json!({"action":"change","target":second,"valid_at":"2024-03-02T00:00:00Z"}),
    );
    let tail = v
        .read(
            "fact_versions",
            json!({"slot":"gate","limit":1,"cursor":page["next_cursor"]}),
        )
        .unwrap();
    assert_eq!(tail["items"][0]["id"], first);
    assert_eq!(tail["total"], 3);
    assert_eq!(tail["items"][0]["state"], "historical");
    assert!(tail["next_cursor"].is_null());
    assert_eq!(
        v.read("memories", json!({"state":"all","entry":"@owner"}))
            .unwrap()["total"],
        0
    );
}

#[test]
fn catalog_distinguishes_direct_citations_hidden_basis_and_dependency_versions() {
    let v = View::new();
    let f = &v.f;
    let citation = f.capture("南门集合");
    let basis=f.ledger.capture(&f.writer,&json!({"session":"s","branch":"background","source":"context","role":"user","text":"时间背景"})).unwrap()["id"].clone();
    let refs = json!([{"id":citation,"start":0,"end":4,"quote":"南门集合"}]);
    let fact = f.adopt("fact", "meeting", "南门集合", json!({"refs":refs}));
    let action = f.adopt(
        "active",
        "gather",
        "提醒我在南门集合",
        json!({"refs":refs,"fact_versions":[fact]}),
    );
    let detail = v.read("memory_detail", json!({"id":action})).unwrap();
    assert_eq!(detail["fact_versions"], json!([fact]));
    let dependency = v.read("fact_dependencies", json!({"id":action})).unwrap();
    assert_eq!(dependency["items"][0]["id"], fact);
    assert_eq!(dependency["items"][0]["state"], "current");
    let receipt = v.read("memory_detail", json!({"id":fact})).unwrap()["approval_id"].clone();
    let key = f
        .draft(
            "episode",
            "event",
            "合成日程",
            json!({"materialize":true,
        "refs":refs,"basis":[citation,basis,receipt]}),
        )
        .unwrap();
    let item = v.read("memory_detail", json!({"id":key})).unwrap();
    assert_eq!(item["sources"][0]["quote"], "南门集合");
    assert_eq!(item["basis"].as_array().unwrap().len(), 2);
    assert!(!item.to_string().contains(receipt.as_str().unwrap()));
    for (id, expected) in [(&citation, "citation"), (&basis, "basis")] {
        let page = v.read("related", json!({"id":id})).unwrap();
        let hit = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == key)
            .unwrap();
        assert_eq!(hit["relation"], expected);
    }
    assert_eq!(
        v.read("memories", json!({"branch":"background"})).unwrap()["total"],
        1
    );
    f.ledger.hide(basis.as_str().unwrap(), false).unwrap();
    assert_eq!(
        v.read("memory_detail", json!({"id":key})).unwrap_err().0,
        "item_unavailable"
    );
    f.ledger.hide(receipt.as_str().unwrap(), false).unwrap();
    assert_eq!(v.read("distribution", json!({})).unwrap()["total"], 0);
    assert_eq!(
        v.read("fact_dependencies", json!({"id":action}))
            .unwrap_err()
            .0,
        "item_unavailable"
    );
}

#[test]
fn review_filters_user_turns_before_paging_and_inspection_returns_unclipped_context() {
    let v = View::new();
    let f = &v.f;
    let mut pairs = Vec::new();
    for i in 0..3 {
        let mut user = format!("AR_%🧭纸张{i}");
        if i == 0 {
            user.push_str(&"不是红色，另有条件。".repeat(120));
        }
        let event = json!({"session":"demo","turn":format!("t{i}"),"user":user,"assistant":format!("收到纸张{i}")});
        pairs.push(f.ledger.capture_turn(&f.writer, &event).unwrap()["ids"].clone());
    }
    let hidden = f
        .owner("note", json!({"text":"AR_%私有手记","privacy":"private"}))
        .unwrap();
    let page = f
        .owner(
            "review",
            json!({"state":"evidence","search":" ar_% ","limit":2}),
        )
        .unwrap();
    assert_eq!(page["total"], 3);
    let tail = f
        .owner(
            "review",
            json!({"state":"evidence","search":"ar_%","limit":2,"cursor":page["next_cursor"]}),
        )
        .unwrap();
    assert_eq!(tail["items"][0]["id"], pairs[0]["user"]);
    assert_eq!(tail["items"][0]["clipped"], true);
    assert!(tail["next_cursor"].is_null());
    let original = f.owner("inspect", json!({"id":pairs[0]["user"]})).unwrap();
    assert_eq!(original["partner"]["id"], pairs[0]["assistant"]);
    assert_eq!(original["partner"]["text"], "收到纸张0");
    assert_eq!(original["clipped"], false);
    let revised=f.owner("revise",json!({"action":"assert","id":pairs[0]["user"],"text":"合成纸张","quote":"AR_%🧭纸张0"})).unwrap();
    let pending = f
        .owner("review", json!({"state":"pending","search":""}))
        .unwrap();
    assert_eq!(pending["items"][0]["id"], revised["id"]);
    let inspected = f.owner("inspect", json!({"id":revised["id"]})).unwrap();
    assert_eq!(inspected["sources"][0]["text"], original["text"]);
    assert_eq!(inspected["sources"][0]["end"], 8);
    f.owner("decide", json!({"id":revised["id"],"accept":true}))
        .unwrap();
    let receipt = v
        .read("memory_detail", json!({"id":revised["id"]}))
        .unwrap()["approval_id"]
        .clone();
    for key in [hidden["id"].clone(), hidden["memory"].clone(), receipt] {
        assert_eq!(
            f.owner("inspect", json!({"id":key})).unwrap_err().0,
            "item_unavailable"
        );
    }
    let old = f
        .owner("review", json!({"state":"current","search":"合成"}))
        .unwrap();
    assert_eq!(old["items"][0]["id"], revised["id"]);
    let new = f
        .owner(
            "revise",
            json!({"id":revised["id"],"action":"correct","text":"改为模型卡纸"}),
        )
        .unwrap();
    let diff = f.owner("inspect", json!({"id":new["id"]})).unwrap();
    assert_eq!(diff["target"]["id"], revised["id"]);
    assert_eq!(diff["target"]["text"], "合成纸张");
    assert_eq!(
        f.owner("review", json!({"state":"adopted","search":""}))
            .unwrap_err()
            .0,
        "invalid_request"
    );
}

#[test]
fn overview_and_snapshot_do_not_count_receipts_private_dialogue_or_hidden_records() {
    let v = View::new();
    let f = &v.f;
    let show = |name: &str| evernook_memory::dashboard(&f.ledger, name, &json!({}), false).unwrap();
    let initial = show("overview");
    assert_eq!(initial["activity"].as_array().unwrap().len(), 7);
    assert_eq!(initial["entry_total"], 0);
    let old = f.adopt("fact", "gate", "合成展会在东门", json!({}));
    let pending = f.draft("soul", "voice", "等待批准", json!({})).unwrap();
    f.owner("note", json!({"text":"仅本机手记","privacy":"private"}))
        .unwrap();
    let note = f.owner("note", json!({"text":"合成旅行手记"})).unwrap();
    let before = show("overview");
    assert_eq!(before["pending_total"], 1);
    assert_eq!(before["reviews"][0]["id"], note["memory"]);
    assert_eq!(before["reviews"][0]["manual"], true);
    assert_eq!(before["entry_total"], 2);
    assert_eq!(before["distribution"]["total"], 2);
    assert_ne!(before["checkpoint"], initial["checkpoint"]);
    for key in ["diagnostics", "dream_at", "memories", "evidence"] {
        assert!(before.get(key).is_none());
    }
    for text in ["@owner", "仅本机", "合成展会", "等待批准", &pending] {
        assert!(!before.to_string().contains(text));
    }
    let snapshot = show("snapshot");
    assert_eq!(snapshot["memories"].as_array().unwrap().len(), 2);
    assert_eq!(
        snapshot["memories"][1]["sources"][0]["quote"],
        "合成展会在东门"
    );
    assert_eq!(snapshot["evidence"].as_array().unwrap().len(), 3);
    let total: i64 = snapshot["activity"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["count"].as_i64().unwrap())
        .sum();
    assert_eq!(total, 3);
    let new = f.adopt(
        "fact",
        "gate",
        "现在改到西门",
        json!({"action":"change","target":old}),
    );
    assert_eq!(show("snapshot")["memories"][0]["id"], new);
    f.ledger.hide(note["id"].as_str().unwrap(), false).unwrap();
    assert_eq!(show("overview")["reviews"], json!([]));
    let query = evernook_memory::dashboard(
        &f.ledger,
        "query",
        &json!({"resource":"memories","kind":"fact"}),
        false,
    )
    .unwrap();
    assert_eq!(query["items"][0]["id"], new);
    assert!(query["checkpoint"].is_string());
    assert!(
        evernook_memory::dashboard(&f.ledger, "query", &json!({"resource":"runs"}), false).is_err()
    );
}

fn has_edge(graph: &Value, src: &str, dst: &str, relation: &str) -> bool {
    graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|edge| edge["source"] == src && edge["target"] == dst && edge["relation"] == relation)
}

#[test]
fn graph_keeps_authorized_revision_dependencies_citations_and_focus_beyond_the_recent_page() {
    let v = View::new();
    let f = &v.f;
    let first = f.adopt(
        "fact",
        "gate",
        "合成展会在东门集合",
        json!({"topic":"工作项目"}),
    );
    let second = f.adopt(
        "fact",
        "gate",
        "合成展会改到北门签到，编号 CY-123",
        json!({"action":"change","target":first,"topic":"工作项目"}),
    );
    let task = f.adopt(
        "active",
        "prep",
        "提前到北门核对签到台",
        json!({"fact_versions":[second],"topic":"工作项目"}),
    );
    let secret = f
        .owner("note", json!({"text":"私密备忘 X-999","privacy":"private"}))
        .unwrap();
    for i in 0..4 {
        f.owner("note", json!({"text":format!("无关的新记录 {i}")}))
            .unwrap();
    }
    let recent = v.read("graph", json!({"limit":2})).unwrap();
    assert_eq!(recent["total_memories"], 7);
    assert_eq!(recent["shown_memories"], 2);
    assert!(!recent.to_string().contains(&first));
    let focus = v
        .read("graph", json!({"focus_id":first,"limit":10}))
        .unwrap();
    assert_eq!(focus["focus"], format!("m:{first}"));
    assert_eq!(focus["total_memories"], 3);
    assert_eq!(focus["truncated"], false);
    assert!(!focus.to_string().contains("无关"));
    assert!(has_edge(
        &focus,
        &format!("m:{first}"),
        &format!("m:{second}"),
        "revise"
    ));
    assert!(has_edge(
        &focus,
        &format!("m:{second}"),
        &format!("m:{task}"),
        "depend"
    ));
    assert!(has_edge(
        &focus,
        "t:工作项目",
        &format!("m:{second}"),
        "topic"
    ));
    let current = v
        .read("graph", json!({"state":"current","topic":"工作项目"}))
        .unwrap();
    assert_eq!(current["shown_memories"], 2);
    assert!(!current.to_string().contains(&first));
    assert!(!current.to_string().contains("@owner"));
    let truncated = v
        .read("graph", json!({"focus_id":first,"limit":1}))
        .unwrap();
    assert_eq!(truncated["total_memories"], 2);
    assert_eq!(truncated["shown_memories"], 1);
    assert_eq!(truncated["truncated"], true);
    let old = v.read("memory_detail", json!({"id":first})).unwrap();
    for key in [
        secret["id"].clone(),
        old["approval_id"].clone(),
        json!("missing"),
    ] {
        assert_eq!(
            v.read("graph", json!({"focus_id":key})).unwrap_err().0,
            "item_unavailable"
        );
    }
    let raw = f.capture("独立未沉淀原话");
    let standalone = v.read("graph", json!({"focus_id":raw})).unwrap();
    assert_eq!(standalone["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(standalone["nodes"][0]["type"], "evidence");
    assert_eq!(standalone["truncated"], false);
    assert!(
        v.read("graph", json!({"focus_id":first,"state":"current"}))
            .is_err()
    );
    let local = f
        .ledger
        .pair("local-viewer", &["browse", "private"])
        .unwrap();
    assert!(
        rpc(&f.ledger, &local, "browse", &json!({"resource":"graph"}))
            .unwrap()
            .to_string()
            .contains("X-999")
    );
    for bad in [
        json!({"limit":0}),
        json!({"limit":121}),
        json!({"limit":true}),
        json!({"topic":"错误主题"}),
    ] {
        assert!(v.read("graph", bad).is_err());
    }
}

#[test]
fn graph_groups_all_ranges_and_removes_hidden_background_inputs_before_limits() {
    let v = View::new();
    let f = &v.f;
    let source = f.capture("甲📚乙，丙丁");
    let basis = f.capture("背景日程参考");
    let key=f.draft("episode","source","两处引文",json!({"materialize":true,
        "refs":[{"id":source,"start":4,"end":6,"quote":"丙丁"},{"id":source,"start":0,"end":3,"quote":"甲📚乙"}],
        "basis":[source,basis]})).unwrap();
    let focused = || {
        v.read("graph", json!({"focus_id":source,"limit":1}))
            .unwrap()
    };
    let graph = focused();
    let eid = format!("e:{}", source.as_str().unwrap());
    let cited = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["source"] == eid)
        .collect::<Vec<_>>();
    assert_eq!(cited.len(), 1);
    assert_eq!(cited[0]["relation"], "cite");
    assert_eq!(cited[0]["ranges"], json!([[0, 3], [4, 6]]));
    assert!(has_edge(
        &graph,
        &format!("e:{}", basis.as_str().unwrap()),
        &format!("m:{key}"),
        "basis"
    ));
    assert_eq!(graph["truncated"], false);
    f.ledger.hide(basis.as_str().unwrap(), false).unwrap();
    let after = focused();
    assert_eq!(after["shown_memories"], 0);
    assert_eq!(after["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(after["truncated"], false);
}

#[test]
fn graph_byte_budget_admits_a_memory_with_all_of_its_sources_or_none() {
    let v = View::new();
    v.f.ledger.write(|db|{
        for n in 0..70 {
            let mut basis=Vec::new();
            for i in 0..7 {
                let text=format!("样本{n}-{i} {}","纸".repeat(300));
                let (id,_)=evernook_storage::capture_local(db,"@review",&json!({"session":"samples",
                    "source":format!("source-{n}-{i}"),"role":"user","text":text}))?;
                basis.push(id);
            }
            evernook_memory::propose(db,&json!({"kind":"episode","slot":format!("graph-{n}"),"text":"记录",
                "materialize":true,"basis":basis,"refs":[{"id":basis[0],"start":0,"end":2,"quote":"样本"}]}))?;
        }
        Ok(())
    }).unwrap();
    let graph = v.read("graph", json!({"limit":120})).unwrap();
    assert_eq!(graph["total_memories"], 70);
    assert_eq!(graph["truncated"], true);
    let shown = graph["shown_memories"].as_u64().unwrap();
    assert!((1..70).contains(&shown));
    let nodes = graph["nodes"].as_array().unwrap();
    let edges = graph["edges"].as_array().unwrap();
    assert_eq!(nodes.len() as u64, shown * 8 + 1);
    assert_eq!(edges.len() as u64, shown * 8);
    let ids = nodes
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect::<std::collections::HashSet<_>>();
    for edge in edges {
        assert!(ids.contains(edge["source"].as_str().unwrap()));
        assert!(ids.contains(edge["target"].as_str().unwrap()));
    }
    assert!(serde_json::to_vec(&graph).unwrap().len() < 512 * 1024);
}

#[test]
fn graph_merge_links_are_resolved_from_the_derived_memory_and_its_parents() {
    let v = View::new();
    let a =
        v.f.owner(
            "note",
            json!({"text":"北岸演习先看潮汐。","topic":"工作项目"}),
        )
        .unwrap();
    let b =
        v.f.owner(
            "note",
            json!({"text":"北岸演习再核对旗号。","topic":"工作项目"}),
        )
        .unwrap();
    let merged =
        v.f.ledger
            .write(|db| {
                evernook_memory::propose(
                    db,
                    &json!({"kind":"insight","slot":"method",
        "text":"北岸演习先核对潮汐和旗号。","topic":"工作项目","materialize":true,"privacy":0,
        "merge":{"parents":[a["memory"],b["memory"]],"subject":"北岸演习"},
        "refs":[{"id":a["id"],"start":0,"end":4,"quote":"北岸演习"},
            {"id":b["id"],"start":0,"end":4,"quote":"北岸演习"}]}),
                )
            })
            .unwrap();
    let graph = v.read("graph", json!({"focus_id":merged})).unwrap();
    for note in [a, b] {
        assert!(has_edge(
            &graph,
            &format!("m:{}", note["memory"].as_str().unwrap()),
            &format!("m:{merged}"),
            "merge"
        ));
    }
    let detail = v.read("memory_detail", json!({"id":merged})).unwrap();
    assert_eq!(detail["merge_of"].as_array().unwrap().len(), 2);
}

#[test]
fn evidence_search_fts_prefilter_matches_ascii_cjk_mixed_and_punctuation_identically() {
    let v = View::new();
    let f = &v.f;
    let samples = [
        "Alpha-Beta_99 记录完成",
        "alpha beta 空格分隔",
        "编号 JM-735 在东楼",
        "编号 JM 735 仅空格",
        "桂花茶会准备两盒乌龙茶叶",
        "单字纸测试样本",
        "纯符号样本 ---///### 结尾",
        "特殊混合 AR_%🧭纸张说明",
    ];
    let mut ids = Vec::new();
    for (i, body) in samples.iter().enumerate() {
        let id = f.capture(body);
        // Pin distinct descending recording times for deterministic ordering checks.
        f.ledger
            .write(|db| {
                db.execute(
                    "UPDATE evidence SET recorded=?1 WHERE id=?2",
                    (
                        format!("2026-01-01T00:00:{i:02}.000000+00:00"),
                        id.as_str().unwrap(),
                    ),
                )?;
                Ok(())
            })
            .unwrap();
        ids.push((id.as_str().unwrap().to_owned(), (*body).to_owned()));
    }
    // Hidden and private evidence must never leak into Normal search results.
    let hidden = f.capture("Alpha-Beta_99 已隐藏");
    f.ledger.hide(hidden.as_str().unwrap(), false).unwrap();
    f.owner(
        "note",
        json!({"text":"Alpha-Beta_99 私密","privacy":"private"}),
    )
    .unwrap();

    for query in [
        "alpha-beta_99",
        "ALPHA",
        "JM-735",
        "jm 735",
        "桂花茶会",
        "乌龙",
        "纸",
        "ar_%🧭",
        "---///###",
        "不存在的短语",
    ] {
        let expected: Vec<String> = ids
            .iter()
            .rev()
            .filter(|(_, body)| {
                body.to_ascii_lowercase()
                    .contains(&query.to_ascii_lowercase())
            })
            .map(|(id, _)| id.clone())
            .collect();
        let res = v
            .read("evidence", json!({"search": query, "limit": 25}))
            .unwrap();
        let actual: Vec<String> = res["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            res["total"].as_u64().unwrap() as usize,
            expected.len(),
            "query={query}"
        );
        assert_eq!(actual, expected, "query={query}");
        for item in res["items"].as_array().unwrap() {
            let start = item["match_start"].as_u64().unwrap() as usize;
            let end = item["match_end"].as_u64().unwrap() as usize;
            assert_eq!(end - start, query.chars().count(), "query={query}");
        }
    }

    // Verify cursor pagination across FTS-prefiltered evidence search.
    let page1 = v
        .read("evidence", json!({"search": "编号", "limit": 1}))
        .unwrap();
    assert_eq!(page1["total"], 2);
    assert_eq!(page1["items"][0]["id"], ids[3].0);
    let page2 = v
        .read(
            "evidence",
            json!({"search": "编号", "limit": 1, "cursor": page1["next_cursor"]}),
        )
        .unwrap();
    assert_eq!(page2["total"], 2);
    assert_eq!(page2["items"][0]["id"], ids[2].0);
    assert!(page2["next_cursor"].is_null());
}
