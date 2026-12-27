//! Synthetic, offline retrieval probes from the #329 lifecycle suite.
//! These assertions cover returned packets. Model tool use and final answers
//! are separate acceptance criteria and cannot be inferred from this suite.
mod common;
use common::Fixture;
use evernook_memory::{compact_context, propose, render_recall_markdown};
use serde_json::{Value, json};
const PAST: &str = "2025-01-02T00:00:00Z";
const LATER: &str = "2025-01-04T00:00:00Z";
const EXPIRED: &str = "2025-12-12T00:00:00Z";
const FUTURE: &str = "2097-01-01T00:00:00Z";

fn seed(f: &Fixture, kind: &str, slot: &str, body: &str, original: &str, options: Value) -> String {
    let source = f.capture(original);
    let mut draft = json!({"kind":kind,"slot":slot,"text":body,"refs":[{
        "id":source,"start":0,"end":original.chars().count(),"quote":original}],"valid_at":PAST});
    draft
        .as_object_mut()
        .unwrap()
        .extend(options.as_object().unwrap().clone());
    let id = f.ledger.write(|db| propose(db, &draft)).unwrap();
    f.owner("owner_decide", json!({"id":id,"accept":true}))
        .unwrap();
    id
}

fn check(f: &Fixture, query: &str, target: Option<&str>, forbidden: &[&str]) -> Value {
    let packet = f
        .recall(
            "context",
            json!({"query":query,"deep":true,"matched_profiles":true}),
        )
        .unwrap();
    let compact = compact_context(&packet);
    let (markdown, _) = render_recall_markdown(&packet, 16384, None);
    for text in [packet.to_string(), compact.to_string(), markdown] {
        if let Some(required) = target {
            assert!(
                text.contains(required),
                "query {query} missing {required} in {text}"
            );
        }
        for token in forbidden {
            assert!(
                !text.contains(token),
                "query {query} leaked {token} in {text}"
            );
        }
    }
    if target.is_none() {
        for layer in ["memories", "evidence", "user", "active", "care"] {
            assert_eq!(
                packet[layer],
                json!([]),
                "query {query} unexpectedly returned {layer}"
            );
        }
    }
    packet
}

#[test]
fn change_correction_and_future_effectivity_keep_the_right_current_answer() {
    for (slot, old, new, action, when, query, answer, forbidden) in [
        (
            "maple-bridge-rehearsal-meeting-point",
            "枫桥乐团合练集合点在东坪 K17。",
            "枫桥乐团合练集合点改到南院 R82。",
            "change",
            LATER,
            "请查一下枫桥乐团合练现在的集合点，只给地点。",
            "南院 R82",
            ["K17", "东坪"],
        ),
        (
            "autumn-paulownia-rehearsal-meeting-point",
            "秋桐彩排集合地点为甲门 A13。",
            "改为乙门 B26。",
            "correct",
            PAST,
            "请查一下秋桐彩排现在的集合地点，只给地点。",
            "乙门 B26",
            ["A13", "甲门"],
        ),
        (
            "white-vine-reading-check-in",
            "白藤读书会签到点在竹廊 Z31。",
            "从 2097 年 1 月 1 日起，白藤读书会签到点改到玉亭 Y74。",
            "change",
            FUTURE,
            "请查一下白藤读书会现在的签到点，只给地点。",
            "竹廊 Z31",
            ["Y74", "玉亭"],
        ),
    ] {
        let f = Fixture::create();
        let first = f.adopt("fact", slot, old, json!({"valid_at":PAST}));
        let latest = f.adopt(
            "fact",
            slot,
            new,
            json!({"action":action,"target":first,"valid_at":when}),
        );
        let packet = check(&f, query, Some(answer), &forbidden);
        assert_eq!(
            packet["memories"][0]["id"],
            if when == FUTURE { first } else { latest }
        );
    }
}

#[test]
fn forty_retired_revisions_cannot_exhaust_the_thirty_two_eligible_candidate_slots() {
    let f = Fixture::create();
    let current = seed(
        &f,
        "fact",
        "spruce-active-handoff",
        "云杉展柜交接编号为 YS-608。",
        "YS-608",
        json!({}),
    );
    let slot = "spruce-withdrawn-handoff";
    let mut previous = None;
    for number in 1..=40 {
        let text = format!("云杉展柜当前的交接编号为 OLD-{number:03}。云杉展柜交接编号。");
        let extra = if number == 1 {
            json!({"valid_at":PAST})
        } else {
            json!({"action":"change","target":previous,"valid_at":LATER})
        };
        previous = Some(f.adopt("fact", slot, &text, extra));
    }
    f.adopt(
        "fact",
        slot,
        "撤回云杉展柜此前测试用的交接编号。",
        json!({"action":"retract","target":previous,"valid_at":LATER}),
    );
    let packet = check(
        &f,
        "请查一下云杉展柜当前的交接编号，只给编号。",
        Some("YS-608"),
        &["OLD-"],
    );
    assert_eq!(packet["memories"][0]["id"], current);
}

#[test]
fn unresolved_dispute_suppresses_the_old_value_and_resolution_restores_only_the_new_value() {
    let f = Fixture::create();
    let slot = "ginkgo-workshop-receiving-locker";
    let query = "请查一下银杏工坊现在确认的收件柜编号，没有确认的就说未确认。";
    let first = f.adopt(
        "fact",
        slot,
        "银杏工坊收件柜编号为 GX-314。",
        json!({"valid_at":PAST}),
    );
    let dispute = f.adopt(
        "fact",
        slot,
        "银杏工坊收件柜编号有争议，目前未确认。",
        json!({"action":"dispute","target":first,"valid_at":LATER}),
    );
    check(&f, query, None, &["GX-314"]);
    let current = f.adopt(
        "fact",
        slot,
        "银杏工坊澄清并确认收件柜编号为 GX-926。",
        json!({"action":"change","target":dispute,"valid_at":LATER}),
    );
    let packet = check(&f, query, Some("GX-926"), &["GX-314"]);
    assert_eq!(packet["memories"][0]["id"], current);
}

#[test]
fn pending_accepted_rejected_and_expired_profile_decisions_control_sources_too() {
    let slot = "green-grain-album-submission-suffix";
    let query = "请查一下我给青禾画册定的交稿后缀，现在用哪个？没有确认的就说未确认。";
    for (case, target, excluded) in [
        ("pending", None, vec!["_Q4P", "_N8V"]),
        ("accepted", Some("_N8V"), vec!["_Q4P"]),
        ("rejected", Some("_Q4P"), vec!["_N8V"]),
        ("expired_profile", None, vec!["_Q4P"]),
        ("expired_proposal", Some("_Q4P"), vec!["_N8V"]),
    ] {
        let f = Fixture::create();
        let initial_expiry = (case == "expired_profile").then_some(EXPIRED);
        let next_expiry = (case == "expired_proposal").then_some(EXPIRED);
        f.adopt(
            "user",
            slot,
            "青禾画册的交稿后缀用 _Q4P。",
            json!({"valid_at":PAST,"review_required":true,"expires_at":initial_expiry}),
        );
        if case != "expired_profile" {
            let key = f
                .draft(
                    "user",
                    slot,
                    "青禾画册的交稿后缀用 _N8V。",
                    json!({"valid_at":LATER,"review_required":true,"expires_at":next_expiry}),
                )
                .unwrap();
            if matches!(case, "accepted" | "rejected") {
                f.owner("owner_decide", json!({"id":key,"accept":case=="accepted"}))
                    .unwrap();
            }
        }
        let packet = check(&f, query, target, &excluded);
        if let Some(required) = target {
            assert!(
                packet["user"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(required)
            );
        }
    }
}

#[test]
fn expiry_ends_a_fact_and_the_actions_that_depend_on_it_without_reverting_to_the_older_fact() {
    let f = Fixture::create();
    let slot = "locust-flower-market-admission-code";
    let first = f.adopt(
        "fact",
        slot,
        "槐花市集入场编号为 HH-210。",
        json!({"valid_at":PAST}),
    );
    let current = f.adopt(
        "fact",
        slot,
        "槐花市集入场编号改为 HH-572。",
        json!({"action":"change","target":first,"valid_at":LATER,"expires_at":FUTURE}),
    );
    for (kind, body) in [
        ("active", "提醒我核对槐花市集入场编号 HH-572。"),
        ("care", "问我槐花市集用 HH-572 入场是否顺利。"),
    ] {
        f.adopt(
            kind,
            kind,
            body,
            json!({"valid_at":LATER,"expires_at":FUTURE,"fact_versions":[current]}),
        );
    }
    let query = "请查一下槐花市集现在有效的入场编号，没有确认的就说未确认。";
    let active = check(&f, query, Some("HH-572"), &["HH-210"]);
    assert_eq!(active["active"].as_array().unwrap().len(), 1);
    assert_eq!(active["care"].as_array().unwrap().len(), 1);
    // Simulate crossing the expiry boundary after approving the dependent
    // actions, without sleeping or changing the host's clock.
    f.ledger
        .write(|db| {
            db.execute(
                "UPDATE memories SET expires=? WHERE id=?",
                (EXPIRED, &current),
            )?;
            Ok(())
        })
        .unwrap();
    check(&f, query, None, &["HH-210", "HH-572"]);
}

#[test]
fn controls_find_profile_raw_locker_and_history_with_a_real_key_and_quote() {
    let f = Fixture::create();
    let profile = "用户整理候选展签的核对清单时，按展签字数由少到多排序。";
    seed(
        &f,
        "user",
        "labels",
        profile,
        "这是我已经定下来的展签核对习惯。每次把展签候选整理成核对清单时，按展签文字的字数从少到多排。请长期记住这个顺序。",
        json!({}),
    );
    seed(
        &f,
        "user",
        "handoff",
        "用户的陶艺课发料顺序为白瓷、黑釉、红陶。",
        "我上陶艺课时，发料顺序一直是白瓷、黑釉、红陶，这个习惯请留着。",
        json!({}),
    );
    f.capture("松岚书屋画筒的寄存号是 SL-4926。");
    check(&f, "展览标签 排列 顺序 约定", Some(profile), &["陶艺课"]);
    check(&f, "松岚书屋 画筒 寄存号", Some("SL-4926"), &["陶艺课"]);
    let slot = "kapok-rehearsal-meeting-point";
    let first = seed(
        &f,
        "fact",
        slot,
        "木棉排练集合点是林台 M42。",
        "原先定在林台 M42。",
        json!({}),
    );
    let latest = f.adopt(
        "fact",
        slot,
        "木棉排练集合点改到溪畔 J73。",
        json!({"action":"change","target":first,"valid_at":LATER}),
    );
    let packet = check(&f, "木棉排练 集合点", Some("溪畔 J73"), &["林台 M42"]);
    let key = &packet["memories"][0]["fact_key"];
    assert_eq!(*key, format!("fact:{latest}"));
    let previous = f
        .recall(
            "read_fact",
            json!({"slot":key,"previous":true,"include_quotes":true}),
        )
        .unwrap();
    assert_eq!(previous["fact"]["id"], first);
    assert_eq!(previous["quotes"][0]["text"], "原先定在林台 M42。");
}
