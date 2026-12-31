mod common;
use common::Fixture;
use serde_json::{Value, json};

fn bytes(value: &Value) -> usize {
    serde_json::to_vec(value).unwrap().len()
}

#[test]
fn map_and_topic_project_only_current_visible_memories_and_check_quotes_again() {
    let f = Fixture::create();
    let current = f.adopt(
        "fact",
        "tool",
        "今日的工作台使用 蓝杉 A9",
        json!({"topic":"软件开发"}),
    );
    f.draft(
        "fact",
        "project",
        "待批准的描述",
        json!({"topic":"工作项目"}),
    )
    .unwrap();
    f.owner("note", json!({"text":"私有话题内容","privacy":"private"}))
        .unwrap();
    let index = f.recall("memory_map", json!({})).unwrap();
    assert_eq!(index["topic_index"].as_array().unwrap().len(), 1);
    assert_eq!(index["topic_index"][0]["topic"], "软件开发");
    assert_eq!(
        index["topic_index"][0]["overview"],
        "今日的工作台使用 蓝杉 A9"
    );
    let body = f
        .recall("read_topic", json!({"topic":"软件开发","budget":512}))
        .unwrap();
    assert_eq!(body["items"][0]["id"], current);
    assert!(bytes(&body) <= 512);
    let quote = |topic: &str| {
        f.recall("read_topic", json!({"topic":topic,"memory_id":current}))
            .unwrap()
    };
    assert_eq!(quote("事实资料")["quotes"], json!([]));
    assert_eq!(
        quote("软件开发")["quotes"][0]["text"],
        "今日的工作台使用 蓝杉 A9"
    );
    let id = body["items"][0]["sources"][0]["id"].as_str().unwrap();
    f.ledger.hide(id, false).unwrap();
    assert_eq!(quote("软件开发")["quotes"], json!([]));
    assert_eq!(
        f.recall("memory_map", json!({})).unwrap()["topic_index"],
        json!([])
    );
    assert_eq!(
        f.recall("read_topic", json!({"topic":"自定义值"}))
            .unwrap_err()
            .0,
        "invalid_topic"
    );
}

#[test]
fn recall_revalidates_vectors_exclusions_and_scope_at_the_snapshot_boundary() {
    let f = Fixture::create();
    let old = f.adopt(
        "fact",
        "locker",
        "雪松保管柜在南面",
        json!({"valid_at":"2023-02-01T00:00:00Z"}),
    );
    let live = f.adopt(
        "fact",
        "locker",
        "在北面",
        json!({"action":"change","target":old,"valid_at":"2024-02-01T00:00:00Z"}),
    );
    let note = f
        .owner("note", json!({"text":"维保记录","topic":"软件开发"}))
        .unwrap();
    let private = f
        .owner("note", json!({"text":"绝密保管柜","privacy":"private"}))
        .unwrap();
    let request = json!({"query":"雪松保管柜","egress":true});
    let lexical = f.recall("context", request.clone()).unwrap();
    assert_eq!(lexical["memories"][0]["id"], live);
    assert_eq!(lexical["retrieval"], "lexical");
    assert_eq!(lexical["topic_index"].as_array().unwrap().len(), 2);
    assert!(!lexical.to_string().contains("绝密"));
    let vectors = vec![
        private["memory"].as_str().unwrap().to_string(),
        old.clone(),
        note["memory"].as_str().unwrap().to_string(),
        note["memory"].as_str().unwrap().to_string(),
    ];
    let with_vectors =
        |args: &Value| evernook_memory::context(&f.ledger, &f.reader, args, &vectors).unwrap();
    let mixed = with_vectors(&request);
    assert_eq!(mixed["retrieval"], "hybrid");
    assert_eq!(mixed["memories"].as_array().unwrap().len(), 2);
    assert!(!mixed.to_string().contains(&old));
    let hidden = with_vectors(&json!({"query":"","exclude_evidence":note["id"]}));
    assert_eq!(hidden["memories"], json!([]));
    let key = f
        .ledger
        .pair("fixture-sensitive", &["recall", "private"])
        .unwrap();
    assert_eq!(
        evernook_memory::validate_context(&f.ledger, &key, &request).unwrap(),
        0
    );
    assert_eq!(
        evernook_memory::validate_context(&f.ledger, &key, &json!({"query":"","egress":false}))
            .unwrap(),
        1
    );
    assert_eq!(
        f.recall(
            "context",
            json!({"query":"","egress":false,"remote_embedding":true})
        )
        .unwrap_err()
        .0,
        "invalid_remote_embedding"
    );
    assert_eq!(
        f.recall("context", json!({"query":"","matched_profiles":null}))
            .unwrap_err()
            .0,
        "invalid_matched_profiles"
    );
    assert!(
        f.recall("context", json!({"query":"","budget":511}))
            .is_err()
    );
    assert!(
        f.recall("context", json!({"query":"","budget":65537}))
            .is_err()
    );
}

#[test]
fn recall_persists_bounded_heat_only_for_displayed_memory() {
    let f = Fixture::create();
    f.adopt("fact", "window", "雪杉项目正在迁移", json!({}));
    let hits = || {
        f.ledger
            .read(|db| {
                Ok(
                    db.query_row("SELECT coalesce(sum(hits),0) FROM recall_heat", [], |r| {
                        r.get::<_, i64>(0)
                    })?,
                )
            })
            .unwrap()
    };
    for _ in 0..2 {
        let bundle = f.recall("context", json!({"query":"雪杉项目"})).unwrap();
        assert_eq!(bundle["memories"].as_array().unwrap().len(), 1);
    }
    assert_eq!(hits(), 0);
    f.owner("flush_heat", json!({})).unwrap();
    f.owner("flush_heat", json!({})).unwrap();
    assert_eq!(hits(), 2);
}

#[test]
fn topic_prefers_a_whole_code_then_current_alias_then_partial_in_hybrid() {
    let f = Fixture::create();
    let topic = "事实资料";
    let old = f.adopt("fact", "entry", "NV-3241", json!({}));
    let current = f.adopt(
        "fact",
        "entry",
        "从右侧进入。",
        json!({"action":"change","target":old}),
    );
    let direct = f.adopt("fact", "primary", "编号NV-3241", json!({}));
    let fragment = f.adopt("fact", "fragment", "NV-3241Z", json!({}));
    let vectors = vec![fragment.clone(), current.clone(), direct.clone()];
    for prefix in ["查".to_string(), "zzz ".repeat(24)] {
        let args = json!({"topic":topic,"query":format!("{prefix}NV-3241")});
        let bundle = evernook_memory::context(&f.ledger, &f.reader, &args, &vectors).unwrap();
        assert_eq!(
            bundle["memories"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["id"].clone())
                .collect::<Vec<_>>(),
            vec![direct.clone(), current.clone(), fragment.clone()]
        );
        assert!(bundle.get("topic_index").is_none());
        assert!(!bundle.to_string().contains(&old));
    }
    let late = json!({"topic":topic,"query":format!("{}NV-3241","zzz ".repeat(24))});
    assert_eq!(f.recall("context", late).unwrap()["memories"], json!([]));
    let direct_source =
        f.recall("read_fact", json!({"slot":"primary"})).unwrap()["fact"]["sources"][0]["id"]
            .clone();
    for budget in [512, 640, 8192] {
        let args = json!({"query":"请查 NV-3241","budget":budget});
        let bundle = evernook_memory::context(&f.ledger, &f.reader, &args, &vectors).unwrap();
        if budget == 8192 {
            assert_eq!(bundle["memories"][0]["id"], direct);
        } else {
            // With no room for both forms, the exact original has priority.
            assert_eq!(bundle["evidence"][0]["id"], direct_source);
            assert_eq!(bundle["evidence"][0]["text"], "编号NV-3241");
            assert!(
                bundle["memories"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| v["id"] == direct)
            );
            assert_eq!(bundle["truncated"], true);
        }
        assert!(bytes(&bundle) <= budget);
    }
}

#[test]
fn whole_code_scoring_cannot_use_contacts_paths_or_artificial_word_boundaries() {
    let f = Fixture::create();
    let code = "TT-4853";
    let focus = f.adopt(
        "fact",
        "link",
        "请去 https://example.org/records/TT-4853 查看。",
        json!({}),
    );
    let fragment = f.adopt("fact", "fragment", "TT-4853Z", json!({}));
    for (egress, expected) in [(true, &fragment), (false, &focus)] {
        let r = evernook_memory::context(
            &f.ledger,
            &f.reader,
            &json!({"query":format!("请查{code}"),"topic":"事实资料","egress":egress}),
            &[fragment.clone(), focus.clone()],
        )
        .unwrap();
        assert_eq!(r["memories"][0]["id"], *expected);
        if egress {
            assert!(!r.to_string().contains("https://"));
        }
    }
    for (i, suffix) in [
        "--EXT",
        "é",
        "\u{0338}Y",
        "\u{2011}EXT",
        "https://example.org/",
    ]
    .iter()
    .enumerate()
    {
        let code = format!("UC-{}", 3410 + i);
        let a = f.adopt(
            "fact",
            &format!("a{i}"),
            &format!("{code}{suffix}"),
            json!({}),
        );
        let b = f.adopt("fact", &format!("b{i}"), &format!("{code}_ZZ"), json!({}));
        let result = evernook_memory::context(
            &f.ledger,
            &f.reader,
            &json!({"query":format!("请查{code}"),"topic":"事实资料"}),
            &[b.clone(), a],
        )
        .unwrap();
        assert_eq!(result["memories"][0]["id"], b);
    }
}

#[test]
fn long_evidence_keeps_scalar_offsets_around_a_whole_code_after_nfkc_expansion() {
    let f = Fixture::create();
    let body = format!(
        "{}再核对 https://example.com/ZX-613 后面的数据。{}请凭ＺＸ－６１３去蓝门。{}",
        "㍿📐 ZX-6138 梧桐取件登记编号。".repeat(190),
        "其它记录。".repeat(94),
        "更多内容。".repeat(60)
    );
    let id = f.capture(&body);
    for i in 0..20 {
        f.capture(&format!("梧桐取件登记编号 ZX-613{i}"));
    }
    for budget in [768, 1024, 2048] {
        let b = f
            .recall(
                "context",
                json!({"query":"梧桐取件登记编号 ZX-613","budget":budget}),
            )
            .unwrap();
        let hit = &b["evidence"][0];
        assert_eq!(hit["id"], id);
        assert_eq!(hit["excerpt"], true);
        let start = hit["start"].as_u64().unwrap() as usize;
        let end = hit["end"].as_u64().unwrap() as usize;
        assert_eq!(
            hit["text"],
            body.chars()
                .skip(start)
                .take(end - start)
                .collect::<String>()
        );
        assert!(
            hit["text"]
                .as_str()
                .unwrap()
                .contains("凭ＺＸ－６１３去蓝门")
        );
        assert!(bytes(&b) <= budget);
    }
    f.ledger.hide(id.as_str().unwrap(), false).unwrap();
    assert!(
        !f.recall("context", json!({"query":"ZX-613"}))
            .unwrap()
            .to_string()
            .contains(id.as_str().unwrap())
    );
}

#[test]
fn topic_uses_only_current_originals_and_redacts_beyond_excerpt_boundaries() {
    let f = Fixture::create();
    let marker = "归档清单";
    let before = "说明。".repeat(900);
    let body = format!(
        "{before}{marker} https://example.invalid/{}",
        "sensitivepath".repeat(120)
    );
    let source = f.capture(&body);
    let start = before.chars().count();
    f.adopt(
        "episode",
        "archive",
        marker,
        json!({"topic":"工作项目","refs":[{
            "id":source,"start":start,"end":start+marker.chars().count(),"quote":marker
        }]}),
    );
    let b = f
        .recall(
            "context",
            json!({"query":marker,"topic":"工作项目","budget":2048,"deep":true}),
        )
        .unwrap();
    let hit = &b["evidence"][0];
    assert_eq!(hit["id"], source);
    assert_eq!(hit["excerpt"], true);
    assert!(
        hit["text"]
            .as_str()
            .unwrap()
            .contains("归档清单 [redacted]")
    );
    assert!(!b.to_string().contains("sensitivepath"));
    assert!(bytes(&b) <= 2048);
    assert!(hit["entry"].is_null());
}

#[test]
fn directed_lookups_do_not_reintroduce_obsolete_numbers_from_assistant_echoes() {
    let f = Fixture::create();
    let old = f.adopt("fact", "receipt", "木盒收据号是 RC-735。", json!({}));
    let stale = f
        .ledger
        .capture(
            &f.writer,
            &json!({"role":"assistant","session":"s","source":"echo","text":"RC-735"}),
        )
        .unwrap();
    let live = f.adopt(
        "fact",
        "receipt",
        "改为 NH-486。",
        json!({"target":old,"action":"correct"}),
    );
    for budget in [640, 8192] {
        let b = f
            .recall(
                "context",
                json!({"query":"RC-735","matched_profiles":true,"deep":true,"budget":budget}),
            )
            .unwrap();
        assert_eq!(b["memories"][0]["id"], live);
        assert!(!b.to_string().contains("RC-735"));
        assert!(!b.to_string().contains(stale["id"].as_str().unwrap()));
        assert!(bytes(&b) <= budget);
    }
    let preserved = f
        .ledger
        .rpc(&f.reader, "evidence", &json!({"evidence":stale["id"]}))
        .unwrap();
    assert_eq!(preserved["text"], "RC-735");
    let separate = f.capture("另一门票仍使用 RC-735。");
    let b = f
        .recall(
            "context",
            json!({"query":"RC-735","matched_profiles":true,"deep":true}),
        )
        .unwrap();
    assert_eq!(b["evidence"][0]["id"], separate);
    assert!(!b.to_string().contains(stale["id"].as_str().unwrap()));
}

#[test]
fn pinned_originals_apply_visibility_before_limit_and_keep_recording_order() {
    let f = Fixture::create();
    let mut ids = vec![];
    for i in 0..13 {
        let result = f.ledger.capture(
            &f.writer,
            &json!({"session":"s","source":format!("p{i}"),"role":"user","text":format!("pin{i}"),
                    "privacy": if i == 11 { 1 } else { 0 }}),
        ).unwrap();
        let id = result["id"].clone();
        f.ledger
            .rpc(&f.writer, "pin", &json!({"evidence":id}))
            .unwrap();
        ids.push(id);
    }
    // Use the same recording timestamp for a group of pins, and a later
    // recording for a lower rowid. Hiding or excluding newer pins must
    // neither leak them nor reduce the number of eligible rows selected.
    f.ledger
        .write(|db| {
            db.execute(
                "UPDATE evidence SET recorded='2025-04-03T00:00:00.000000+00:00'",
                [],
            )?;
            db.execute(
                "UPDATE evidence SET recorded='2025-04-04T00:00:00.000000+00:00' WHERE source='p0'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    f.ledger.hide(ids[10].as_str().unwrap(), false).unwrap();
    let mut args = json!({"query":"","budget":16384,"exclude_evidence":ids[12]});
    let selected = |bundle: &Value| {
        bundle["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                assert_eq!(item["pinned"], true);
                item["id"].clone()
            })
            .collect::<Vec<_>>()
    };
    let expected = |order: [usize; 8]| order.map(|i| ids[i].clone());
    assert_eq!(
        selected(&f.recall("context", args.clone()).unwrap()),
        expected([0, 9, 8, 7, 6, 5, 4, 3])
    );
    let private = f.ledger.pair("private", &["recall", "private"]).unwrap();
    let outbound = evernook_memory::context(&f.ledger, &private, &args, &[]).unwrap();
    assert_eq!(selected(&outbound), expected([0, 9, 8, 7, 6, 5, 4, 3]));
    args["egress"] = json!(false);
    let packet = evernook_memory::context(&f.ledger, &private, &args, &[]).unwrap();
    assert_eq!(selected(&packet), expected([0, 11, 9, 8, 7, 6, 5, 4]));
}

#[test]
fn preface_includes_current_actions_safe_preferences_and_explicit_pins() {
    let f = Fixture::create();
    let note = f.capture("长期显示");
    f.ledger
        .rpc(&f.writer, "pin", &json!({"evidence":note}))
        .unwrap();
    f.draft(
        "user",
        "answer_detail",
        "以后回答时，尽量简短一点。",
        json!({}),
    )
    .unwrap();
    f.draft(
        "active",
        "review",
        "明天提醒我检查，核对页码",
        json!({"materialize":true}),
    )
    .unwrap();
    let empty = f.recall("context", json!({"query":""})).unwrap();
    assert_eq!(empty["evidence"][0]["pinned"], true);
    assert_eq!(empty["user"][0]["slot"], "answer_detail");
    assert_eq!(empty["active"].as_array().unwrap().len(), 1);
    assert_eq!(
        f.recall("context", json!({"query":"","exclude_evidence":note}))
            .unwrap()["evidence"],
        json!([])
    );
}

#[test]
fn second_pass_keeps_the_exact_source_intact_when_it_fits() {
    let f = Fixture::create();
    let text = format!("{}青瓷批号的编号是 EVC-721。", "普通内容。".repeat(85));
    let key = f.capture(&text);
    let full = f
        .recall("context", json!({"query":"青瓷批号编号","budget":2048}))
        .unwrap();
    assert_eq!(full["evidence"][0]["id"], key);
    assert_eq!(full["evidence"][0]["text"], text);
    assert!(full["evidence"][0].get("excerpt").is_none());
    assert!(bytes(&full) <= 2048);
}

#[test]
fn matched_host_expands_graph_without_widening_direct_lookups() {
    let f = Fixture::create();
    let project = f.adopt(
        "fact",
        "aurora_db",
        "Project Aurora depends on RiverDB.",
        json!({}),
    );
    let port = f.adopt(
        "fact",
        "river_port",
        "RiverDB binds to PortConfig JM-808.",
        json!({}),
    );
    let calibration = f.adopt(
        "episode",
        "port_calib",
        "PortConfig JM-808 requires quarterly calibration.",
        json!({}),
    );
    let memories = |query: &str| {
        f.recall(
            "context",
            json!({"query":query,"matched_profiles":true,"egress":true,"budget":16384}),
        )
        .unwrap()["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let expanded = memories("Project Aurora");
    assert_eq!(expanded.first(), Some(&project));
    assert!(expanded.contains(&port) && expanded.contains(&calibration));

    let by_code = memories("JM-808");
    assert!(by_code.contains(&port) && !by_code.contains(&project));
    for query in [
        "Project Aurora 现在用哪个库？",
        "current Project Aurora database",
    ] {
        assert_eq!(memories(query), vec![project.clone()], "{query}");
    }
}

#[test]
fn directed_profiles_backfill_adjacent_and_bounded_ordered_han_pairs() {
    let f = Fixture::create();
    let direct = f.adopt("user", "brush", "清洗刷具宜换温水", json!({}));
    let related = f.adopt("user", "primer", "底漆宜薄涂", json!({}));
    f.adopt("user", "other", "底色及面漆要一致", json!({}));
    f.adopt("user", "paper", "仅在晴日晒纸", json!({}));
    let ids = |q: &str| {
        f.recall("context", json!({"query":q,"matched_profiles":true}))
            .unwrap()["user"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids("怎样涂刷底漆 怎么清洗刷具"), vec![direct, related]);
    assert!(ids("").is_empty());
    assert!(ids("玄武岩").is_empty());
    let computing = f.adopt("user", "computing", "计算机科学资料按主题收纳", json!({}));
    f.adopt("user", "reverse", "科计资料另记", json!({}));
    f.adopt("user", "gap", "计及其余科目", json!({}));
    f.adopt("user", "list", "计、算机科目分开", json!({}));
    assert_eq!(ids("怎样查找计科"), vec![computing]);
    let literal = f.adopt("user", "short", "计科另看目录", json!({}));
    assert_eq!(ids("计科"), vec![literal]);
}

#[test]
fn directed_profiles_preserve_supporting_and_independent_originals() {
    let f = Fixture::create();
    let main = f.adopt("user", "film", "胶片冲洗记录的格式为横版", json!({}));
    let other = f.adopt(
        "user",
        "stamps",
        "我保存邮票时格式为竖版，票据 VQ907",
        json!({}),
    );
    let independent = f.capture("备忘录的格式随意");
    let pack = |query: &str| {
        f.recall(
            "context",
            json!({"query":query,"matched_profiles":true,"deep":true}),
        )
        .unwrap()
    };
    let b = pack("胶片冲洗 格式");
    assert_eq!(b["user"].as_array().unwrap().len(), 1);
    assert_eq!(b["user"][0]["id"], main);
    assert!(!b.to_string().contains("邮票"));
    assert!(b.to_string().contains(independent.as_str().unwrap()));
    let both = pack("胶片冲洗和邮票 格式");
    assert!(both.to_string().contains(&other));
    assert!(both.to_string().contains("邮票"));
    let explicit = pack("胶片冲洗 格式 VQ907");
    assert!(explicit["evidence"].to_string().contains("VQ907"));
}

#[test]
fn directed_requests_disambiguate_named_objects_but_retain_followups_and_pins() {
    let f = Fixture::create();
    let lake = f.adopt("fact", "lake", "星湖营地帐篷的领取号是 XH-506。", json!({}));
    let forest = f.adopt(
        "fact",
        "forest",
        "竹海营地帐篷的领取号是 ZH-307。",
        json!({}),
    );
    let more = f.capture("更正，这个营地帐篷的领取号换成 XH-682。");
    let both = f.capture("竹海营地帐篷的领取号 ZH-307 与星湖营地不同。");
    let pack = |q: &str| {
        f.recall(
            "context",
            json!({"query":q,"matched_profiles":true,"deep":true}),
        )
        .unwrap()
    };
    let requested = pack("星湖营地 帐篷 领取号");
    assert_eq!(requested["memories"].as_array().unwrap().len(), 1);
    assert_eq!(requested["memories"][0]["id"], lake);
    assert_eq!(requested["evidence"].as_array().unwrap().len(), 3);
    assert!(requested.to_string().contains(more.as_str().unwrap()));
    assert!(requested.to_string().contains(both.as_str().unwrap()));
    let explicit = pack("星湖营地 帐篷 领取号 ZH-307");
    assert!(explicit.to_string().contains(&forest));
    assert!(
        pack("星湖营地和竹海营地 帐篷 领取号")
            .to_string()
            .contains(&forest)
    );
    let id = f.recall("read_fact", json!({"slot":"forest"})).unwrap()["fact"]["sources"][0]["id"]
        .clone();
    f.ledger
        .rpc(&f.writer, "pin", &json!({"evidence":id}))
        .unwrap();
    let pinned = pack("星湖营地帐篷的领取号");
    assert_eq!(pinned["evidence"][0]["id"], id);
    assert_eq!(pinned["evidence"][0]["pinned"], true);
}

#[test]
fn directed_original_selection_uses_visible_context_and_explicit_query_terms() {
    let f = Fixture::create();
    let first = f.capture("紫藤摄影展的到达时间为九点。");
    let other = f.capture("山海讲座的到达时间为十点，记录 ZX421。");
    let pack = |q: &str| {
        f.recall("context", json!({"query":q,"matched_profiles":true}))
            .unwrap()
    };
    let selected = pack("紫藤摄影展 到达 时间");
    assert_eq!(selected["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(selected["evidence"][0]["id"], first);
    assert!(
        pack("紫藤摄影展 到达 时间 ZX421")
            .to_string()
            .contains(other.as_str().unwrap())
    );
}

#[test]
fn equal_rank_original_candidates_preserve_descending_recorded_order_and_budget_caps() {
    let f = Fixture::create();
    // Create 18 originals with identical body so FTS5 BM25 scores tie
    // identically, with distinct recorded timestamps.
    let mut ids = Vec::new();
    for i in 0..18 {
        let id = f.capture("山谷观测站巡检记录");
        f.ledger
            .write(|db| {
                db.execute(
                    "UPDATE evidence SET recorded=?1 WHERE id=?2",
                    (
                        format!("2026-02-01T00:00:{i:02}.000000+00:00"),
                        id.as_str().unwrap(),
                    ),
                )?;
                Ok(())
            })
            .unwrap();
        ids.push(id.as_str().unwrap().to_owned());
    }
    // Exclude the newest (#17); top 12 must be #16 down to #5 in exact recorded DESC order.
    let packet = f
        .recall(
            "context",
            json!({
                "query": "山谷观测站 巡检记录",
                "deep": true,
                "budget": 16384,
                "exclude_evidence": ids[17]
            }),
        )
        .unwrap();
    let got: Vec<&str> = packet["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    let expected: Vec<&str> = (5..17).rev().map(|i| ids[i].as_str()).collect();
    assert_eq!(got, expected);
    assert!(bytes(&packet) <= 16384);

    // Verify exact byte cap on read_fact with include_quotes around the 1-byte
    // "true"/"false" boundary using a quote long enough to exceed the 512B minimum budget.
    let long_body = format!("山谷观测站位于北坡，{}", "说明文字".repeat(120));
    let long_id = f.adopt("fact", "station_long", &long_body, json!({}));
    let full_long = f
        .recall(
            "read_fact",
            json!({"slot": format!("fact:{long_id}"), "include_quotes": true, "budget": 8192}),
        )
        .unwrap();
    assert_eq!(full_long["truncated"], false);
    let full_len = bytes(&full_long);
    assert!(full_len > 512);
    // Budget == full_len fits untruncated; budget == full_len - 1 must truncate cleanly within cap.
    let fit = f
        .recall(
            "read_fact",
            json!({"slot": format!("fact:{long_id}"), "include_quotes": true, "budget": full_len}),
        )
        .unwrap();
    assert_eq!(fit["truncated"], false);
    assert_eq!(bytes(&fit), full_len);
    let tight = f
        .recall(
            "read_fact",
            json!({"slot": format!("fact:{long_id}"), "include_quotes": true, "budget": full_len - 1}),
        )
        .unwrap();
    assert_eq!(tight["truncated"], true);
    assert!(bytes(&tight) < full_len);
}
