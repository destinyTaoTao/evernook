mod common;
use common::Fixture;
use evernook_memory::{
    DEFAULT_SIMILARITY_FLOOR, NoopReranker, RerankDoc, Reranker, VectorHit, context,
    context_scored, context_with_reranker, read_items, rpc,
};
use evernook_storage::Result;
use serde_json::{Value, json};

fn bytes(value: &Value) -> usize {
    serde_json::to_vec(value).unwrap().len()
}

struct KeywordReranker {
    boost_word: &'static str,
}

impl Reranker for KeywordReranker {
    fn rerank(&self, _query: &str, docs: &[RerankDoc<'_>]) -> Result<Option<Vec<f32>>> {
        Ok(Some(
            docs.iter()
                .map(|doc| {
                    if doc.text.contains(self.boost_word) {
                        10.0
                    } else {
                        0.1
                    }
                })
                .collect(),
        ))
    }
}

#[test]
fn context_scored_drops_weak_vector_only_hits_and_ranks_dual_lane_above_single_lane() {
    let f = Fixture::create();
    let lex_only = f.adopt("episode", "lex_only", "桂花茶会筹备步骤说明", json!({}));
    let dual = f.adopt("episode", "dual", "桂花茶会准备乌龙茶叶", json!({}));
    let strong_vec = f.adopt("episode", "strong_vec", "茶室器材已经摆放整齐", json!({}));
    let weak_vec = f.adopt("episode", "weak_vec", "完全无关的天气播报", json!({}));
    let nan_vec = f.adopt("episode", "nan_vec", "另一条无关备注", json!({}));

    let hits = vec![
        VectorHit {
            id: strong_vec.clone(),
            similarity: 0.88,
        },
        VectorHit {
            id: dual.clone(),
            similarity: 0.84,
        },
        VectorHit {
            id: weak_vec.clone(),
            similarity: DEFAULT_SIMILARITY_FLOOR - 0.10,
        },
        VectorHit {
            id: nan_vec.clone(),
            similarity: f32::NAN,
        },
    ];
    let packet =
        context_scored(&f.ledger, &f.reader, &json!({"query": "桂花茶会"}), &hits).unwrap();
    assert_eq!(packet["retrieval"], "hybrid");
    let ids: Vec<&str> = packet["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    // Dual-lane consensus rises to #1; strong vector-only hit survives; weak/NaN vector-only hits are dropped.
    assert_eq!(ids[0], dual);
    assert!(ids.contains(&lex_only.as_str()));
    assert!(ids.contains(&strong_vec.as_str()));
    assert!(!ids.contains(&weak_vec.as_str()));
    assert!(!ids.contains(&nan_vec.as_str()));

    // Raising similarity_floor explicitly drops strong_vec too, while keeping dual (still matched lexically).
    let strict = context_scored(
        &f.ledger,
        &f.reader,
        &json!({"query": "桂花茶会", "similarity_floor": 0.90}),
        &hits,
    )
    .unwrap();
    let strict_ids: Vec<&str> = strict["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(!strict_ids.contains(&strong_vec.as_str()));
    assert!(strict_ids.contains(&dual.as_str()));
    assert!(strict_ids.contains(&lex_only.as_str()));

    // Invalid similarity_floor fails closed.
    assert_eq!(
        context_scored(
            &f.ledger,
            &f.reader,
            &json!({"query": "桂花茶会", "similarity_floor": 1.5}),
            &hits,
        )
        .unwrap_err()
        .0,
        "invalid_similarity_floor"
    );

    // Rank-only wrapper keeps backward compatibility for legacy &[String] callers.
    let legacy = context(
        &f.ledger,
        &f.reader,
        &json!({"query": "桂花茶会"}),
        std::slice::from_ref(&weak_vec),
    )
    .unwrap();
    let legacy_ids: Vec<&str> = legacy["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(legacy_ids.contains(&weak_vec.as_str()));
}

#[test]
fn custom_reranker_reorders_non_exact_candidates_without_breaking_exact_code_priority() {
    let f = Fixture::create();
    let exact = f.adopt("fact", "code", "展台预约编号 JM-735 在北门", json!({}));
    let first = f.adopt("episode", "e1", "展台布置方案甲，待核对", json!({}));
    let second = f.adopt("episode", "e2", "展台布置方案乙，包含重点清单", json!({}));

    let hits = vec![
        VectorHit {
            id: first.clone(),
            similarity: 0.90,
        },
        VectorHit {
            id: second.clone(),
            similarity: 0.85,
        },
    ];
    let baseline = context_with_reranker(
        &f.ledger,
        &f.reader,
        &json!({"query": "展台预约编号 JM-735"}),
        &hits,
        &NoopReranker,
    )
    .unwrap();
    let reranked = context_with_reranker(
        &f.ledger,
        &f.reader,
        &json!({"query": "展台预约编号 JM-735"}),
        &hits,
        &KeywordReranker {
            boost_word: "重点清单",
        },
    )
    .unwrap();
    let base_ids: Vec<&str> = baseline["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    let re_ids: Vec<&str> = reranked["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    // Exact-code record remains strictly #1 in both runs.
    assert_eq!(base_ids[0], exact);
    assert_eq!(re_ids[0], exact);
    // Custom reranker promotes `second` ahead of `first` among trailing candidates.
    assert_eq!(re_ids[1], second);
    assert_eq!(re_ids[2], first);
}

#[test]
fn mmr_suppresses_near_duplicates_under_tight_budget_so_diverse_memory_fits() {
    let f = Fixture::create();
    let mut dups = Vec::new();
    for i in 0..5 {
        let pad = "，请提前准备好白瓷茶具和乌龙茶叶并确认签到流程。";
        dups.push(f.adopt(
            "episode",
            &format!("dup{i}"),
            &format!("桂花茶会筹备记录{pad}"),
            json!({}),
        ));
    }
    let diverse = f.adopt(
        "episode",
        "diverse",
        "桂花茶会场地改至西苑竹林亭，雨天转入南楼展厅。",
        json!({}),
    );

    // Feed all candidates with high vector scores so duplicates sit ahead of `diverse` before MMR.
    let mut hits: Vec<VectorHit> = dups
        .iter()
        .enumerate()
        .map(|(i, id)| VectorHit {
            id: id.clone(),
            similarity: 0.96 - i as f32 * 0.01,
        })
        .collect();
    hits.push(VectorHit {
        id: diverse.clone(),
        similarity: 0.80,
    });

    // Tight 1024-byte budget cannot hold all 6 episodes; MMR promotes `diverse` ahead of duplicates.
    let tight = context_scored(
        &f.ledger,
        &f.reader,
        &json!({"query": "桂花茶会", "budget": 1024}),
        &hits,
    )
    .unwrap();
    assert!(bytes(&tight) <= 1024);
    let tight_ids: Vec<&str> = tight["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(
        tight_ids.contains(&diverse.as_str()),
        "expected diverse memory to fit under tight budget; got {tight_ids:?}"
    );
    assert!(tight_ids.len() < 6);
}

#[test]
fn actr_heat_prefers_durable_confirmed_facts_over_equally_old_episodes_without_deleting() {
    let f = Fixture::create();
    let mut hits = Vec::new();
    // Place 4 high-similarity lead items so the two competing stale records sit
    // in the mid-rank pool where ACT-R kind decay and salience decide ordering.
    for i in 0..4 {
        let lead = f.adopt(
            "episode",
            &format!("lead{i}"),
            &format!("最新置顶事项{i}"),
            json!({}),
        );
        hits.push(VectorHit {
            id: lead,
            similarity: 0.99 - i as f32 * 0.01,
        });
    }
    let episode = f.adopt("episode", "ep_old", "南岸步道维护计划说明", json!({}));
    let fact = f.adopt("fact", "fact_old", "南岸步道维护计划说明", json!({}));
    let old_stamp = "2025-01-01T00:00:00.000000+00:00";
    f.ledger
        .write(|db| {
            db.execute(
                "UPDATE memories SET known=?1, decided=?1, valid=?1 WHERE id IN (?2, ?3)",
                (old_stamp, &episode, &fact),
            )?;
            db.execute("UPDATE memories SET approval=NULL WHERE id=?", [&episode])?;
            Ok(())
        })
        .unwrap();

    // Put `episode` ahead of `fact` in input order with identical similarity;
    // ACT-R kind-aware decay + confirmed-fact salience must lift `fact` above `episode`,
    // while keeping both records visible (ranking-only, never deleting).
    hits.push(VectorHit {
        id: episode.clone(),
        similarity: 0.70,
    });
    hits.push(VectorHit {
        id: fact.clone(),
        similarity: 0.70,
    });
    let packet = context_scored(&f.ledger, &f.reader, &json!({"query": ""}), &hits).unwrap();
    let ids: Vec<&str> = packet["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    let fact_pos = ids.iter().position(|&id| id == fact).unwrap();
    let ep_pos = ids.iter().position(|&id| id == episode).unwrap();
    assert!(
        fact_pos < ep_pos,
        "expected confirmed fact before stale episode; got {ids:?}"
    );
}

#[test]
fn read_items_rechecks_indexed_facts_at_the_requested_instant() {
    let f = Fixture::create();
    let body = "实验楼入口是东门，联系 lab@example.org。";
    let refs = json!([{"id":f.capture(body),"start":0,"end":body.chars().count(),"quote":body}]);
    let old = f.adopt(
        "fact",
        "lab_gate",
        body,
        json!({"valid_at": "2024-01-01T00:00:00Z", "refs":refs}),
    );
    let summary = f.adopt("episode", "old_gate", "从东门入楼。", json!({"refs":refs}));
    let new = f.adopt(
        "fact",
        "lab_gate",
        "实验楼入口改为北门。",
        json!({"action":"change", "target":old, "valid_at":"2024-06-01T00:00:00Z"}),
    );
    let note = f.adopt("episode", "lab_note", "今日领取门卡。", json!({}));
    let private = f
        .owner("note", json!({"text":"私密记录", "privacy":"private"}))
        .unwrap();
    let point = "2024-02-01T08:00:00+08:00";
    let index = f
        .recall(
            "context",
            json!({"query":"实验楼入口", "detail":"index", "as_of":point}),
        )
        .unwrap();
    let id = &index["memories"][0]["id"];
    assert_eq!(*id, old);
    let request = json!({
        "ids":[id, new, private["memory"], note, summary, id],
        "as_of":index["as_of"], "include_quotes":true
    });
    let batch = f.recall("read_items", request.clone()).unwrap();
    assert_eq!(batch["as_of"], index["as_of"]);
    assert_eq!(batch["items"].as_array().unwrap().len(), 2);
    assert_eq!(batch["items"][0]["id"], old);
    assert_eq!(batch["items"][1]["id"], note);
    assert_eq!(
        batch["items"][0]["quotes"][0]["text"],
        batch["items"][0]["text"]
    );
    assert!(
        batch["items"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[redacted]")
    );
    assert!(!batch.to_string().contains("lab@example.org"));
    let limited = f
        .recall(
            "read_items",
            json!({
                "ids":[old], "as_of":point, "include_quotes":true, "budget":512
            }),
        )
        .unwrap();
    assert_eq!(limited["as_of"], index["as_of"]);
    assert!(bytes(&limited) <= 512);
    assert_eq!(limited["truncated"], true);
    let current = f.recall("read_items", json!({"ids":[old, new]})).unwrap();
    assert_eq!(current["items"].as_array().unwrap().len(), 1);
    assert_eq!(current["items"][0]["id"], new);
    assert!(current.get("as_of").is_none());
    assert_eq!(
        f.recall("read_items", json!({"ids":[old, new],"as_of":null}))
            .unwrap(),
        current
    );
    let source = batch["items"][0]["sources"][0]["id"].as_str().unwrap();
    let excluded = f
        .recall(
            "read_items",
            json!({"ids":[old,new], "as_of":point, "exclude_evidence":source}),
        )
        .unwrap();
    assert_eq!(excluded["items"], json!([]));
    f.ledger.hide(source, false).unwrap();
    let withdrawn = f.recall("read_items", request).unwrap();
    assert_eq!(withdrawn["items"], json!([batch["items"][1]]));
    for invalid in [json!("not-a-date"), json!(true)] {
        assert_eq!(
            f.recall("read_items", json!({"ids":[old],"as_of":invalid}))
                .unwrap_err()
                .0,
            "invalid_timestamp"
        );
    }
}

#[test]
fn read_items_at_never_falls_back_from_corrected_private_or_expired_facts() {
    let f = Fixture::create();
    let wrong = f.adopt(
        "fact",
        "desk",
        "东区。",
        json!({"valid_at":"2024-01-01T00:00:00Z"}),
    );
    let fixed = f.adopt(
        "fact",
        "desk",
        "西区。",
        json!({"action":"correct","target":wrong}),
    );
    let text = "改到北区。";
    let source = f
        .ledger
        .capture(
            &f.writer,
            &json!({
                "session":"s","source":"desk","role":"user","privacy":1,"text":text
            }),
        )
        .unwrap();
    let private = f.adopt(
        "fact",
        "desk",
        text,
        json!({
            "action":"change","target":fixed,"valid_at":"2024-02-01T00:00:00Z",
            "expires_at":"2024-03-01T00:00:00Z",
            "refs":[{"id":source["id"],"start":0,"end":text.chars().count(),"quote":text}]
        }),
    );
    let token = f
        .ledger
        .pair("local_reader", &["recall", "private"])
        .unwrap();
    let lookup = |as_of: &str, egress: bool| {
        let batch = read_items(
            &f.ledger,
            &token,
            &json!({
                "ids":[wrong,fixed,private], "as_of":as_of, "egress":egress
            }),
        )
        .unwrap();
        batch["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(lookup("2024-01-01T00:00:00Z", true), [fixed.as_str()]);
    assert!(lookup("2024-02-01T00:00:00Z", true).is_empty());
    assert_eq!(lookup("2024-02-01T00:00:00Z", false), [private.as_str()]);
    assert!(lookup("2024-03-01T00:00:00Z", false).is_empty());
}

#[test]
fn progressive_disclosure_index_summary_and_read_items_enforce_bounds_and_visibility() {
    let f = Fixture::create();
    let long_fact_body = format!(
        "星桥工作室的长期规范：{}",
        "请保持文档结构清晰并且核对每一处原话引用。".repeat(20)
    );
    let fact_id = f.adopt(
        "fact",
        "studio_rule",
        &long_fact_body,
        json!({"topic": "软件开发"}),
    );
    let ep_body = "星桥工作室上周完成了\n多行说明，联系 owner@example.org 核对。";
    let ep_id = f.adopt(
        "episode",
        "studio_ep",
        ep_body,
        json!({"topic": "工作项目"}),
    );
    let private = f
        .owner(
            "note",
            json!({"text": "星桥工作室私密记录", "privacy": "private"}),
        )
        .unwrap();
    let private_id = private["memory"].as_str().unwrap().to_owned();

    // 1. L0 Index mode returns compact cards <= 120 chars abstract + citation counts.
    let index_packet = f
        .recall("context", json!({"query": "星桥工作室", "detail": "index"}))
        .unwrap();
    assert_eq!(index_packet["detail"], "index");
    let full_packet = f
        .recall("context", json!({"query": "星桥工作室", "detail": "full"}))
        .unwrap();
    assert!(full_packet.get("detail").is_none());
    assert!(bytes(&index_packet) < bytes(&full_packet));

    let cards = index_packet["memories"].as_array().unwrap();
    assert_eq!(cards.len(), 2);
    let fact_card = cards.iter().find(|c| c["id"] == fact_id).unwrap();
    assert_eq!(fact_card["kind"], "fact");
    assert_eq!(fact_card["topic"], "软件开发");
    assert_eq!(fact_card["fact_key"], format!("fact:{fact_id}"));
    assert!(fact_card["slot"].is_null());
    assert_eq!(fact_card["citations"], 1);
    assert!(fact_card["valid_at"].is_string());
    assert!(fact_card.get("text").is_none());
    let abs = fact_card["abstract"].as_str().unwrap();
    assert!(abs.chars().count() <= 120);
    assert!(abs.ends_with('…'));
    assert!(!abs.contains('\n'));

    // Egress redaction applies BEFORE clipping to 120 chars.
    let ep_card = cards.iter().find(|c| c["id"] == ep_id).unwrap();
    let ep_abs = ep_card["abstract"].as_str().unwrap();
    assert!(ep_abs.contains("[redacted]"));
    assert!(!ep_abs.contains("owner@example.org"));
    assert!(!ep_abs.contains('\n'));

    // 2. L1 Summary mode clips text to <= 280 chars with clipped=true and keeps sources/citations.
    let summary_packet = f
        .recall(
            "context",
            json!({"query": "星桥工作室", "detail": "summary"}),
        )
        .unwrap();
    assert_eq!(summary_packet["detail"], "summary");
    let sum_fact = summary_packet["memories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == fact_id)
        .unwrap();
    assert_eq!(sum_fact["clipped"], true);
    assert_eq!(sum_fact["citations"], 1);
    assert!(sum_fact["text"].as_str().unwrap().chars().count() <= 280);

    // Invalid detail value fails closed.
    assert_eq!(
        f.recall("context", json!({"query": "星桥", "detail": "verbose"}))
            .unwrap_err()
            .0,
        "invalid_detail"
    );

    // 3. Batch L2 drilldown (`read_items`) re-verifies visibility, deduplicates, attaches quotes, and respects egress.
    let batch = rpc(
        &f.ledger,
        &f.reader,
        "read_items",
        &json!({
            "ids": [&fact_id, &private_id, &ep_id, &fact_id, "nonexistent_id"],
            "include_quotes": true
        }),
    )
    .unwrap();
    let items = batch["items"].as_array().unwrap();
    // Private and nonexistent IDs are silently omitted; duplicate fact_id is deduplicated.
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], fact_id);
    assert_eq!(items[0]["text"], long_fact_body);
    assert_eq!(items[0]["fact_key"], format!("fact:{fact_id}"));
    assert_eq!(items[0]["quotes"].as_array().unwrap().len(), 1);
    assert_eq!(items[1]["id"], ep_id);
    assert!(items[1]["text"].as_str().unwrap().contains("[redacted]"));
    assert!(
        items[1]["quotes"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[redacted]")
    );

    // Authorized local private reader with egress=false can read private_id via direct `read_items`.
    let priv_reader = f.ledger.pair("priv-batch", &["recall", "private"]).unwrap();
    let local_batch = read_items(
        &f.ledger,
        &priv_reader,
        &json!({"ids": [&private_id], "egress": false, "include_quotes": true}),
    )
    .unwrap();
    assert_eq!(local_batch["items"].as_array().unwrap().len(), 1);
    assert_eq!(local_batch["items"][0]["id"], private_id);

    // Hiding the backing evidence immediately hides the item from `read_items`.
    let ep_source = items[1]["sources"][0]["id"].as_str().unwrap().to_owned();
    f.ledger.hide(&ep_source, false).unwrap();
    let after_hide = read_items(&f.ledger, &f.reader, &json!({"ids": [&ep_id, &fact_id]})).unwrap();
    let after_ids: Vec<&str> = after_hide["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(after_ids, vec![fact_id.as_str()]);

    // Superseded fact is no longer current and is omitted from `read_items`.
    let updated = f.adopt(
        "fact",
        "studio_rule",
        "星桥工作室的新版规范",
        json!({"action": "change", "target": fact_id}),
    );
    let after_change =
        read_items(&f.ledger, &f.reader, &json!({"ids": [&fact_id, &updated]})).unwrap();
    let changed_ids: Vec<&str> = after_change["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(changed_ids, vec![updated.as_str()]);

    // Invalid `read_items` inputs fail closed.
    assert_eq!(
        read_items(&f.ledger, &f.reader, &json!({"ids": []}))
            .unwrap_err()
            .0,
        "invalid_arguments"
    );
    let too_many: Vec<String> = (0..33).map(|i| format!("id{i}")).collect();
    assert_eq!(
        read_items(&f.ledger, &f.reader, &json!({"ids": too_many}))
            .unwrap_err()
            .0,
        "invalid_arguments"
    );
}
