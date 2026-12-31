//! Integration tests for the deterministic temporal/intent query router
//! (`Lane::Temporal`) and point-in-time bi-temporal fact recall (`context.as_of`).
use chrono::DateTime;
use evernook_memory::{owner, parse_temporal_window, propose, rpc};
use evernook_storage::{Ledger, capture_local, id};
use serde_json::{Value, json};

struct Book {
    _dir: tempfile::TempDir,
    ledger: Ledger,
    reader: String,
}

impl Book {
    fn create() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::create(dir.path().join("book")).unwrap();
        let reader = ledger.pair("temporal-reader", &["recall"]).unwrap();
        Self {
            _dir: dir,
            ledger,
            reader,
        }
    }

    fn recall(&self, op: &str, args: Value) -> evernook_storage::Result<Value> {
        rpc(&self.ledger, &self.reader, op, &args)
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_at(
    f: &Book,
    kind: &str,
    slot: &str,
    body: &str,
    occurred_at: &str,
    valid_at: &str,
    privacy: i64,
    extra: Value,
) -> (String, String) {
    let (ev, mem) = f
        .ledger
        .write(|db| {
            let (ev, _) = capture_local(
                db,
                "@notes",
                &json!({
                    "session": "temporal",
                    "source": id(),
                    "role": "user",
                    "text": body,
                    "occurred_at": occurred_at,
                    "privacy": privacy,
                }),
            )?;
            let mut draft = json!({
                "kind": kind,
                "slot": slot,
                "text": body,
                "privacy": privacy,
                "valid_at": valid_at,
                "refs": [{"id": ev, "start": 0, "end": body.chars().count(), "quote": body}],
            });
            draft
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let mem = propose(db, &draft)?;
            Ok((ev, mem))
        })
        .unwrap();
    owner(
        &f.ledger,
        "owner_decide",
        &json!({"id": mem, "accept": true}),
    )
    .unwrap();
    (ev, mem)
}

fn memory_ids(packet: &Value) -> Vec<&str> {
    packet["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect()
}

#[test]
fn temporal_query_router_boosts_explicit_and_relative_windows_against_ledger_calendar() {
    let f = Book::create();

    // Record evidence in +08:00 local calendar:
    // 2026-04-15T00:30:00+08:00 == 2026-04-14T16:30:00Z (April 15 in +08:00, April 14 in UTC).
    let (_, m_2025) = publish_at(
        &f,
        "episode",
        "trip.2025",
        "去年夏天去青城山徒步并整理了路线笔记。",
        "2025-07-05T10:00:00+08:00",
        "2025-07-05T10:00:00+08:00",
        0,
        json!({}),
    );
    let (_, m_jan_cafe) = publish_at(
        &f,
        "episode",
        "cafe.jan",
        "一月在北巷咖啡馆试喝了水洗耶加雪菲。",
        "2026-01-20T14:00:00+08:00",
        "2026-01-20T14:00:00+08:00",
        0,
        json!({}),
    );
    let (_, m_mar) = publish_at(
        &f,
        "episode",
        "sprint.mar",
        "完成了春季检索基准压测与日志归档。",
        "2026-03-10T11:00:00+08:00",
        "2026-03-10T11:00:00+08:00",
        0,
        json!({}),
    );
    let (_, m_last_week_cafe) = publish_at(
        &f,
        "episode",
        "cafe.lastwk",
        "在南门咖啡馆讨论了插件发布节奏。",
        "2026-04-08T15:00:00+08:00",
        "2026-04-08T15:00:00+08:00",
        0,
        json!({}),
    );
    let (_, m_today_cn) = publish_at(
        &f,
        "episode",
        "today.cn",
        "凌晨零点半核对了上线检查清单。",
        "2026-04-15T00:30:00+08:00",
        "2026-04-15T00:30:00+08:00",
        0,
        json!({}),
    );

    // Anchor at 2026-04-14T16:30:00Z -> resolves to 2026-04-15 in ledger's +08:00 calendar!
    let anchor = "2026-04-14T16:30:00Z";

    // 1. "今天" resolves to 2026-04-15 (+08:00), hitting m_today_cn (even though UTC day is Apr 14).
    let today_pkt = f
        .recall(
            "context",
            json!({"query": "今天核对了什么？", "as_of": anchor, "budget": 8192}),
        )
        .unwrap();
    let today_ids = memory_ids(&today_pkt);
    assert_eq!(today_ids[0], m_today_cn, "packet: {today_pkt}");

    // 2. "上周的咖啡馆" boosts last week's cafe note above January's cafe note.
    let last_wk_pkt = f
        .recall(
            "context",
            json!({"query": "上周的咖啡馆讨论了什么", "as_of": anchor, "budget": 8192}),
        )
        .unwrap();
    let last_wk_ids = memory_ids(&last_wk_pkt);
    assert_eq!(last_wk_ids[0], m_last_week_cafe, "packet: {last_wk_pkt}");
    if let Some(jan_pos) = last_wk_ids.iter().position(|&id| id == m_jan_cafe) {
        assert!(jan_pos > 0);
    }

    // 3. "in March" and "上个月" surface the March 2026 memory at rank #1.
    for q in ["what happened in March?", "上个月完成了什么"] {
        let pkt = f
            .recall(
                "context",
                json!({"query": q, "as_of": anchor, "budget": 8192}),
            )
            .unwrap();
        let ids = memory_ids(&pkt);
        assert_eq!(ids[0], m_mar, "query `{q}` packet: {pkt}");
    }

    // 4. Explicit ISO date range `2026-01-01..2026-01-31` surfaces January memory #1.
    let range_pkt = f
        .recall(
            "context",
            json!({"query": "2026-01-01..2026-01-31 喝过什么咖啡", "as_of": anchor, "budget": 8192}),
        )
        .unwrap();
    assert_eq!(memory_ids(&range_pkt)[0], m_jan_cafe);

    // 5. Relative "去年" and explicit "in 2025" surface the 2025 memory #1.
    for q in ["去年去哪里徒步", "hiking notes in 2025"] {
        let pkt = f
            .recall(
                "context",
                json!({"query": q, "as_of": anchor, "budget": 8192}),
            )
            .unwrap();
        assert_eq!(memory_ids(&pkt)[0], m_2025, "query `{q}` packet: {pkt}");
    }
}

#[test]
fn matched_host_recalls_calendar_windows_without_widening_direct_lookups() {
    let f = Book::create();
    let (_, march) = publish_at(
        &f,
        "episode",
        "sprint.mar",
        "归档检索基准压测日志。",
        "2026-03-10T11:00:00+08:00",
        "2026-03-10T11:00:00+08:00",
        0,
        json!({}),
    );
    let recall = |query: &str, anchor: &str| {
        f.recall(
            "context",
            json!({"query":query,"matched_profiles":true,"egress":true,
                   "budget":16384,"as_of":anchor}),
        )
        .unwrap()
    };
    let april = "2026-04-14T16:30:00Z";
    for query in ["what happened in March?", "上个月做了什么？"] {
        assert_eq!(
            memory_ids(&recall(query, april)),
            [march.as_str()],
            "{query}"
        );
    }
    for query in ["上个月的 JM-808", "上个月的项目现在用哪个库？"] {
        assert!(memory_ids(&recall(query, april)).is_empty(), "{query}");
    }
    let agenda = recall("今天需要催办哪些事情？", "2026-03-10T11:00:00+08:00");
    assert!(memory_ids(&agenda).is_empty());
}

#[test]
fn as_of_resolves_point_in_time_facts_across_change_correct_expiry_and_topic_modes() {
    let f = Book::create();

    let (_, v1) = publish_at(
        &f,
        "fact",
        "venue",
        "活动场地在东楼A厅。",
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:00:00Z",
        0,
        json!({"topic": "事实资料"}),
    );
    let (_, v2) = publish_at(
        &f,
        "fact",
        "venue",
        "活动场地改为西楼B厅。",
        "2026-03-01T00:00:00Z",
        "2026-03-01T00:00:00Z",
        0,
        json!({"topic": "事实资料", "action": "change", "target": v1}),
    );
    let (_, v3) = publish_at(
        &f,
        "fact",
        "venue",
        "活动场地迁至北楼C厅。",
        "2026-05-01T00:00:00Z",
        "2026-05-01T00:00:00Z",
        0,
        json!({
            "topic": "事实资料",
            "action": "change",
            "target": v2,
            "expires_at": "2026-06-01T00:00:00Z",
        }),
    );

    // Retroactive correction on a separate slot (`lead`): v_err is corrected at the same valid_at.
    let (_, lead_err) = publish_at(
        &f,
        "fact",
        "lead",
        "项目负责人是林初。",
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:00:00Z",
        0,
        json!({"topic": "事实资料"}),
    );
    let (_, lead_fix) = publish_at(
        &f,
        "fact",
        "lead",
        "项目负责人是周岚。",
        "2026-01-02T00:00:00Z",
        "2026-01-01T00:00:00Z",
        0,
        json!({"topic": "事实资料", "action": "correct", "target": lead_err}),
    );

    // 1. As of Feb 2026 -> v1 ("东楼A厅") is effective, NOT v2/v3; lead is corrected to "周岚".
    let feb = f
        .recall(
            "context",
            json!({"query": "活动场地", "as_of": "2026-02-01T00:00:00Z", "budget": 8192}),
        )
        .unwrap();
    assert_eq!(feb["as_of"], "2026-02-01T00:00:00.000000+00:00");
    assert_eq!(memory_ids(&feb), vec![v1.as_str()]);

    let feb_lead = f
        .recall(
            "context",
            json!({"query": "项目负责人", "as_of": "2026-02-01T00:00:00Z", "budget": 8192}),
        )
        .unwrap();
    assert_eq!(memory_ids(&feb_lead), vec![lead_fix.as_str()]);

    // 2. Topic-scoped context with `as_of` also returns historical v1.
    let feb_topic = f
        .recall(
            "context",
            json!({
                "query": "活动场地",
                "topic": "事实资料",
                "as_of": "2026-02-01T00:00:00Z",
                "budget": 8192
            }),
        )
        .unwrap();
    assert_eq!(memory_ids(&feb_topic), vec![v1.as_str()]);

    // 3. As of Apr 2026 -> v2 ("西楼B厅") is effective.
    let apr = f
        .recall(
            "context",
            json!({"query": "活动场地", "as_of": "2026-04-01T00:00:00Z", "budget": 8192}),
        )
        .unwrap();
    assert_eq!(memory_ids(&apr), vec![v2.as_str()]);

    // 4. As of May 15 2026 -> v3 ("北楼C厅") is effective.
    let may = f
        .recall(
            "context",
            json!({"query": "活动场地", "as_of": "2026-05-15T00:00:00Z", "budget": 8192}),
        )
        .unwrap();
    assert_eq!(memory_ids(&may), vec![v3.as_str()]);

    // 5. As of Jul 2026 (after v3 expiry) -> no active venue fact.
    let jul = f
        .recall(
            "context",
            json!({"query": "活动场地", "as_of": "2026-07-01T00:00:00Z", "budget": 8192}),
        )
        .unwrap();
    assert!(memory_ids(&jul).is_empty(), "expected expired: {jul}");

    // 6. Malformed `as_of` fails closed with `invalid_timestamp`.
    let err = f
        .recall(
            "context",
            json!({"query": "活动场地", "as_of": "not-a-date"}),
        )
        .unwrap_err();
    assert_eq!(err.0, "invalid_timestamp");
}

#[test]
fn temporal_lane_and_as_of_enforce_strict_privacy_withdrawal_and_egress() {
    let f = Book::create();
    f.ledger.init_vault("temporal-vault-passphrase").unwrap();
    let private_reader = f
        .ledger
        .pair("priv-reader", &["recall", "private"])
        .unwrap();

    // Normal visible March memory + Normal March memory that will be hidden.
    let (_, m_normal) = publish_at(
        &f,
        "fact",
        "march.pub",
        "星桥公开里程碑在三月完成验收。",
        "2026-03-10T09:00:00Z",
        "2026-03-10T09:00:00Z",
        0,
        json!({}),
    );
    let (ev_hidden, m_hidden) = publish_at(
        &f,
        "episode",
        "march.hidden",
        "三月临时草稿稍后将被隐藏。",
        "2026-03-12T09:00:00Z",
        "2026-03-12T09:00:00Z",
        0,
        json!({}),
    );
    // Private March memory with a distinct Private local timezone offset (+14:00).
    let (_, m_private) = publish_at(
        &f,
        "fact",
        "march.priv",
        "私密体检报告编号 PX-8841 在三月入库。",
        "2026-03-15T09:00:00+14:00",
        "2026-03-15T09:00:00+14:00",
        1,
        json!({}),
    );
    // Secret evidence in March must never appear in any recall lane.
    let writer = f.ledger.pair("chat-app", &["capture"]).unwrap();
    f.ledger
        .capture(
            &writer,
            &json!({
                "session": "temporal",
                "source": id(),
                "role": "user",
                "text": "绝密三月口令 SEC-9999",
                "occurred_at": "2026-03-18T09:00:00Z",
                "privacy": 2,
            }),
        )
        .unwrap();

    // Hide ev_hidden before querying.
    f.ledger.hide(&ev_hidden, false).unwrap();

    // Normal reader querying "in March" with `as_of`: sees ONLY m_normal.
    let norm_pkt = f
        .recall(
            "context",
            json!({
                "query": "milestones in March",
                "as_of": "2026-04-01T00:00:00Z",
                "budget": 8192
            }),
        )
        .unwrap();
    let norm_text = norm_pkt.to_string();
    let norm_ids = memory_ids(&norm_pkt);
    assert!(norm_ids.contains(&m_normal.as_str()));
    assert!(!norm_ids.contains(&m_hidden.as_str()));
    assert!(!norm_ids.contains(&m_private.as_str()));
    assert!(!norm_text.contains("PX-8841"));
    assert!(!norm_text.contains("SEC-9999"));

    // Private reader with egress=true MUST STILL stay in Normal ceiling (no Private leak!).
    let priv_egress_pkt = rpc(
        &f.ledger,
        &private_reader,
        "context",
        &json!({
            "query": "in March",
            "as_of": "2026-04-01T00:00:00Z",
            "egress": true,
            "budget": 8192
        }),
    )
    .unwrap();
    assert!(!memory_ids(&priv_egress_pkt).contains(&m_private.as_str()));
    assert!(!priv_egress_pkt.to_string().contains("PX-8841"));

    // Private reader with egress=false sees Private + Normal, never hidden or Secret.
    let priv_local_pkt = rpc(
        &f.ledger,
        &private_reader,
        "context",
        &json!({
            "query": "in March",
            "as_of": "2026-04-01T00:00:00Z",
            "egress": false,
            "budget": 8192
        }),
    )
    .unwrap();
    let priv_ids = memory_ids(&priv_local_pkt);
    assert!(priv_ids.contains(&m_normal.as_str()));
    assert!(priv_ids.contains(&m_private.as_str()));
    assert!(!priv_ids.contains(&m_hidden.as_str()));
    assert!(!priv_local_pkt.to_string().contains("SEC-9999"));
}

#[test]
fn non_temporal_queries_preserve_exact_order_parity_with_zero_temporal_interference() {
    let f = Book::create();

    let (_, m_code) = publish_at(
        &f,
        "fact",
        "inv.code",
        "采购清单 INV-2026-03 已完成核验。",
        "2025-06-01T00:00:00Z",
        "2025-06-01T00:00:00Z",
        0,
        json!({}),
    );
    let (_, m_march_other) = publish_at(
        &f,
        "episode",
        "march.other",
        "三月团队例会记录了普通待办。",
        "2026-03-15T00:00:00Z",
        "2026-03-15T00:00:00Z",
        0,
        json!({}),
    );
    let (_, m_roast_exact) = publish_at(
        &f,
        "episode",
        "coffee.a",
        "星桥烘焙工坊浅烘豆子风味评测：浅烘豆子风味偏柑橘与白桃。",
        "2025-04-01T00:00:00Z",
        "2025-04-01T00:00:00Z",
        0,
        json!({}),
    );
    let (_, m_roast_partial) = publish_at(
        &f,
        "episode",
        "coffee.b",
        "星桥烘焙工坊记录了浅烘豆子风味的普通备忘。",
        "2026-04-01T00:00:00Z",
        "2026-04-01T00:00:00Z",
        0,
        json!({}),
    );

    let anchor = DateTime::parse_from_rfc3339("2026-04-20T12:00:00+00:00").unwrap();
    // Alphanumeric code INV-2026-03 must NOT trigger temporal routing for March 2026!
    assert!(parse_temporal_window("INV-2026-03 核验状态", anchor).is_none());
    assert!(parse_temporal_window("星桥烘焙工坊浅烘豆子风味", anchor).is_none());

    let code_pkt = f
        .recall(
            "context",
            json!({"query": "INV-2026-03 核验状态", "budget": 8192}),
        )
        .unwrap();
    assert!(code_pkt.get("as_of").is_none());
    let code_ids = memory_ids(&code_pkt);
    assert_eq!(code_ids[0], m_code);
    assert!(!code_ids.contains(&m_march_other.as_str()));

    let lex_pkt = f
        .recall(
            "context",
            json!({"query": "星桥烘焙工坊浅烘豆子风味", "budget": 8192}),
        )
        .unwrap();
    assert!(lex_pkt.get("as_of").is_none());
    let lex_ids = memory_ids(&lex_pkt);
    assert_eq!(lex_ids[0], m_roast_exact);
    assert!(lex_ids.contains(&m_roast_partial.as_str()));
}

#[test]
fn invalid_date_ranges_fall_back_to_valid_cues_and_since_year_spans_to_present() {
    let f = Book::create();
    let (_, m_2024) = publish_at(
        &f,
        "episode",
        "log.2024",
        "旧版巡检档案归档于二零二四年。",
        "2024-05-01T10:00:00+08:00",
        "2024-05-01T10:00:00+08:00",
        0,
        json!({}),
    );
    let (_, m_2025) = publish_at(
        &f,
        "episode",
        "log.2025",
        "完成春季版本架构整理与脚本备份。",
        "2025-07-05T10:00:00+08:00",
        "2025-07-05T10:00:00+08:00",
        0,
        json!({}),
    );
    let (_, m_2026_yest) = publish_at(
        &f,
        "episode",
        "log.yest",
        "核对了西门会场的灯光布置方案。",
        "2026-04-14T15:00:00+08:00",
        "2026-04-14T15:00:00+08:00",
        0,
        json!({}),
    );
    let (_, m_2026_today) = publish_at(
        &f,
        "episode",
        "log.today",
        "凌晨零点半复核了上线检查清单。",
        "2026-04-15T00:30:00+08:00",
        "2026-04-15T00:30:00+08:00",
        0,
        json!({}),
    );

    // Anchor: 2026-04-15T00:30:00+08:00.
    let anchor = "2026-04-14T16:30:00Z";

    // Invalid ISO range + "昨天" recovers yesterday's memory.
    let yest_pkt = f
        .recall(
            "context",
            json!({"query": "2026-02-30..2026-03-01 昨天发生了什么", "as_of": anchor, "budget": 8192}),
        )
        .unwrap();
    assert_eq!(memory_ids(&yest_pkt)[0], m_2026_yest, "packet: {yest_pkt}");

    // Invalid Chinese month-day range + "今天" recovers today's memory.
    let today_pkt = f
        .recall(
            "context",
            json!({"query": "3月32日到15日 今天记录", "as_of": anchor, "budget": 8192}),
        )
        .unwrap();
    assert_eq!(
        memory_ids(&today_pkt)[0],
        m_2026_today,
        "packet: {today_pkt}"
    );

    // "since 2025" covers both 2025 and 2026 memories up through anchor, excluding 2024.
    let since_pkt = f
        .recall(
            "context",
            json!({"query": "updates since 2025", "as_of": anchor, "budget": 8192}),
        )
        .unwrap();
    let since_ids = memory_ids(&since_pkt);
    assert!(
        since_ids.contains(&m_2025.as_str()),
        "missing 2025: {since_pkt}"
    );
    assert!(
        since_ids.contains(&m_2026_today.as_str()),
        "missing 2026 today (since 2025 must not cap at 2026-01-01): {since_pkt}"
    );
    assert!(
        !since_ids.contains(&m_2024.as_str()),
        "should exclude 2024: {since_pkt}"
    );
}
