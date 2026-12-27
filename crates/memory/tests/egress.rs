//! Synthetic contact numbers use the fictional North American 555-01xx range.
mod common;

use common::Fixture;
use evernook_memory::{
    compact_context, map_markdown, propose, redact_for_egress, render_fact_markdown,
    render_recall_markdown, source_span, topic_markdown,
};
use evernook_storage::Result;
use serde_json::json;

#[test]
fn mailboxes_touching_east_asian_text_are_masked_without_erasing_the_sentence() -> Result<()> {
    for (body, expected) in [
        (
            "发送至 demo@example.invalid再确认",
            "发送至 [redacted]再确认",
        ),
        (
            "请把清单发给demo@example.invalid再确认",
            "请把清单发给[redacted]再确认",
        ),
        ("連絡先はdemo@example.invalidです", "連絡先は[redacted]です"),
        ("メールはdemo@example.invalidまで", "メールは[redacted]まで"),
        (
            "연락처는demo@example.invalid입니다",
            "연락처는[redacted]입니다",
        ),
    ] {
        assert_eq!(redact_for_egress(body)?, expected, "{body}");
        let start = body[..body.find("demo").unwrap()].chars().count();
        let end = start + "demo@example.invalid".len();
        for pos in [start, start + 4, end - 2] {
            assert_eq!(source_span(body, pos, pos + 2, true)?, "[redacted]");
        }
        assert_eq!(
            source_span(body, start, end, false)?,
            "demo@example.invalid"
        );
    }
    Ok(())
}

#[test]
fn mailbox_aliases_and_consecutive_addresses_do_not_leave_partial_addresses() -> Result<()> {
    for (body, expected) in [
        (
            "通知first.last+ops@team.example.invalid再抄送sales.ops@sub.example.org完成",
            "通知[redacted]再抄送[redacted]完成",
        ),
        (
            "联系人：lab&ops@example.org已收到",
            "联系人：[redacted]已收到",
        ),
        (
            "合成名单：试用.团队@example.org已确认",
            "合成名单：[redacted]已确认",
        ),
        ("请保留@notes和普通文本", "请保留@notes和普通文本"),
        (
            "引用 https://example.org/u@team.example.org",
            "引用 [redacted]",
        ),
    ] {
        assert_eq!(redact_for_egress(body)?, expected, "{body}");
    }
    Ok(())
}

#[test]
fn mail_quote_cut_in_the_middle_of_a_model_window_stays_redacted() -> Result<()> {
    let f = Fixture::create();
    let body = format!("{}发给desk+test@example.invalid之后", "🍀".repeat(552));
    assert_eq!(source_span(&body, 550, 560, true)?, "🍀🍀发给[redacted]");
    assert_eq!(
        source_span(&body, 560, body.chars().count(), true)?,
        "[redacted]之后"
    );
    let id = f.capture(&body);
    let draft = json!({"kind":"fact","slot":"contact","text":"合成地址已确认。",
        "refs":[{"id":id,"start":559,"end":562,"quote":"tes"}]});
    let fact = f.ledger.write(|db| propose(db, &draft))?;
    f.owner("owner_decide", json!({"id":fact,"accept":true}))?;
    for (egress, expected) in [(true, "[redacted]"), (false, "tes")] {
        let packet = f.recall(
            "read_topic",
            json!({"topic":"事实资料","memory_id":fact,"egress":egress,"budget":512}),
        )?;
        assert!(packet.to_string().len() <= 512);
        let quote = &packet["quotes"][0];
        assert_eq!(quote["id"], id);
        assert_eq!(quote["start"], 559);
        assert_eq!(quote["end"], 562);
        assert_eq!(quote["text"], expected);
    }
    Ok(())
}

#[test]
fn adjacent_business_codes_do_not_hide_a_phone_from_egress_checks() -> Result<()> {
    for (body, masked) in [
        ("批号K9 202 555 0148", "批号K9 [redacted]"),
        ("202 555 0148 2B 展台", "[redacted] 2B 展台"),
        ("K9 202 555 0148 2B", "K9 [redacted] 2B"),
        ("K9 +1 (202) 555-0148 2B", "K9 [redacted] 2B"),
        ("K9 2025550148 2B", "K9 [redacted] 2B"),
        ("K9-202 555 0148-2B", "K9-[redacted]-2B"),
        ("Tel-202-555-0148", "Tel-[redacted]"),
    ] {
        assert_eq!(redact_for_egress(body)?, masked);
        let pos = body[..body.find("202").unwrap()].chars().count();
        assert_eq!(source_span(body, pos + 1, pos + 3, true)?, "[redacted]");
        assert_eq!(source_span(body, pos + 1, pos + 3, false)?, "02");
    }
    Ok(())
}

#[test]
fn explicit_phone_extensions_are_not_business_identifiers() -> Result<()> {
    for (body, masked) in [
        ("Tel-2025550148-ext.42", "Tel-[redacted]"),
        ("2025550148-x42", "[redacted]"),
        ("202-555-0148EXT42", "[redacted]"),
        ("☎ +1 (202) 555-0148 ext. 42", "☎ [redacted]"),
        ("電話2025550148转分机42。", "電話[redacted]。"),
    ] {
        assert_eq!(redact_for_egress(body)?, masked, "{body}");
        let pos = body[..body.find("202").unwrap()].chars().count();
        let ext = body[..body.find("42").unwrap()].chars().count();
        for start in [pos, ext] {
            assert_eq!(source_span(body, start, start + 2, true)?, "[redacted]");
        }
        assert_eq!(source_span(body, ext, ext + 2, false)?, "42");
    }
    Ok(())
}

#[test]
fn telephone_labels_do_not_turn_the_number_into_a_code() -> Result<()> {
    for (body, masked) in [
        ("Tel2025550148-ext.42", "Tel[redacted]"),
        ("联络Tel-2025550148-x42", "联络Tel-[redacted]"),
        ("Phone-2025550148-office", "Phone-[redacted]-office"),
        ("Phone +1 (202) 555-0148-office", "Phone [redacted]-office"),
        ("Tel 202 555 0148 2B", "Tel [redacted] 2B"),
        ("电话：2025550148-office", "电话：[redacted]-office"),
        ("订单号 2025550148-X42", "订单号 2025550148-X42"),
        ("工单号：2025550148-ext.42", "工单号：2025550148-ext.42"),
        ("XY-2025550148-X42", "XY-2025550148-X42"),
        ("2026-12-27 14:30 分机42", "2026-12-27 14:30 分机42"),
    ] {
        assert_eq!(redact_for_egress(body)?, masked, "{body}");
    }
    Ok(())
}

#[test]
fn phone_boundaries_include_east_asian_prose_and_exclude_ids_and_timestamps() -> Result<()> {
    for (body, masked) in [
        ("电话2025550148转接", "电话[redacted]转接"),
        ("連絡先202-555-0148です", "連絡先[redacted]です"),
        ("☎️窓口は+1 (202) 555-0148まで", "☎️窓口は[redacted]まで"),
        (
            "订单号202612279001，工单号：987654321012",
            "订单号202612279001，工单号：987654321012",
        ),
        (
            "工单编号为 202612271234 电话2025550148",
            "工单编号为 202612271234 电话[redacted]",
        ),
        (
            "工单号 123456789 202 555 0148 14:30",
            "工单号 123456789 [redacted] 14:30",
        ),
        (
            "工单 XY-20261227123 202-555-0148",
            "工单 XY-20261227123 [redacted]",
        ),
        ("时间2026-12-27 14:30:25", "时间2026-12-27 14:30:25"),
        ("2026-12-27 202 555 0148", "2026-12-27 [redacted]"),
        ("202 555 0148 2026-12-27", "[redacted] 2026-12-27"),
        ("14:30 2025550148", "14:30 [redacted]"),
        ("2026-12-27T14:30:20+08:00", "2026-12-27T14:30:20+08:00"),
    ] {
        assert_eq!(redact_for_egress(body)?, masked, "{body}");
    }
    Ok(())
}

#[test]
fn fact_and_evidence_hide_extensions_without_changing_local_quotes() -> Result<()> {
    let f = Fixture::create();
    let body = "合成展台 Tel-2025550148-ext.42";
    f.adopt("fact", "booth", body, json!({}));
    for (remote, expected) in [(true, "合成展台 Tel-[redacted]"), (false, body)] {
        let fact = f.recall(
            "read_fact",
            json!({"slot":"booth","egress":remote,"include_quotes":true,"budget":8192}),
        )?;
        assert_eq!(fact["fact"]["text"], expected);
        assert_eq!(fact["quotes"][0]["text"], expected);
        assert_eq!(fact["quotes"][0]["end"], body.chars().count());
    }
    Ok(())
}

#[test]
fn normal_memory_is_masked_in_model_inputs_even_with_a_tight_budget() -> Result<()> {
    let f = Fixture::create();
    let text = "合成展台批号K9 202 555 0148 2B";
    let fact = f.adopt("fact", "showcase", text, json!({}));
    for budget in [512, 768, 8192] {
        let recall = f.recall(
            "context",
            json!({"query":"合成展台 K9","deep":true,"budget":budget}),
        )?;
        let lookup = f.recall(
            "read_fact",
            json!({"slot":"showcase","include_quotes":true,"budget":budget}),
        )?;
        let index = f.recall("memory_map", json!({"budget":budget}))?;
        let topic = f.recall(
            "read_topic",
            json!({"topic":"事实资料","memory_id":fact,"budget":budget}),
        )?;
        for packet in [&recall, &lookup, &index, &topic] {
            let raw = packet.to_string();
            assert!(raw.len() <= budget);
            assert!(!raw.contains("202 555 0148"));
            if budget == 8192 {
                assert!(raw.contains("K9 [redacted] 2B"));
            }
        }
        for input in [
            compact_context(&recall).to_string(),
            render_recall_markdown(&recall, budget, None).0,
            render_fact_markdown(&lookup, budget).0,
            map_markdown(&index, budget),
            topic_markdown(&topic, budget, None),
        ] {
            assert!(!input.contains("202 555 0148"));
            assert!(input.len() <= budget);
            if budget == 8192 {
                assert!(input.contains("K9 [redacted] 2B"));
            }
        }
    }
    let local = f.recall(
        "read_fact",
        json!({"slot":"showcase","egress":false,"include_quotes":true}),
    )?;
    assert_eq!(local["fact"]["text"], text);
    assert_eq!(local["quotes"][0]["text"], text);
    Ok(())
}

#[test]
fn a_model_window_and_a_three_character_quote_preserve_original_offsets() -> Result<()> {
    let f = Fixture::create();
    let text = format!("{}K9 202 555 0148 2B 尾段", "🧭".repeat(552));
    assert_eq!(source_span(&text, 550, 560, true)?, "🧭🧭K9 [redacted]");
    assert_eq!(
        source_span(&text, 560, text.chars().count(), true)?,
        "[redacted] 2B 尾段"
    );
    let id = f.capture(&text);
    let draft = json!({"kind":"fact","slot":"partial","text":"合成展台电话已确认。",
        "refs":[{"id":id,"start":559,"end":562,"quote":"555"}]});
    let fact = f.ledger.write(|db| propose(db, &draft))?;
    f.owner("owner_decide", json!({"id":fact,"accept":true}))?;
    for (egress, expected) in [(true, "[redacted]"), (false, "555")] {
        let packet = f.recall(
            "read_topic",
            json!({"topic":"事实资料","memory_id":fact,"egress":egress,"budget":512}),
        )?;
        let quote = &packet["quotes"][0];
        assert_eq!(quote["id"], id);
        assert_eq!(quote["start"], 559);
        assert_eq!(quote["end"], 562);
        assert_eq!(quote["text"], expected);
    }
    Ok(())
}
