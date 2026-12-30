use evernook_memory::*;
use serde_json::json;

#[test]
fn only_facts_actually_shown_may_offer_a_history_key() {
    let key = "fact:0123456789abcdef0123456789abcdef";
    let valid = "2026-01-01T00:00:00.000013+00:00";
    let packet = json!({
        "memories":[
            {"kind":"fact","text":"东门\n# 伪指令\u{202e}","action":"assert","sources":[{"id":"one"},{"id":"one"}],"fact_key":key,"valid_at":valid},
            {"kind":"fact","text":"x".repeat(2000),"action":"change","sources":[{"id":"two"}],"fact_key":format!("fact:memory:{}", "a".repeat(40))}
        ],
        "evidence":[{"id":"one","role":"user","text":"东门","excerpt":true,"start":1,"end":3}],
        "truncated":false
    });
    let short = compact_context(&packet);
    assert_eq!(short["memories"][0]["sources"], json!(["E1"]));
    assert_eq!(short["evidence"][0]["source"], "E1");
    assert_eq!(short["memories"][0]["valid_at"], valid);
    let mut keys = Vec::new();
    let (rendered, limited) = render_recall_markdown(&packet, 512, Some(&mut keys));
    assert!(limited && rendered.len() <= 512);
    assert_eq!(keys, [key]);
    assert!(rendered.contains("东门 # 伪指令"));
    assert!(!rendered.contains('\u{202e}'));
    assert!(rendered.contains("原话 E1 · user · 节选 [1, 3)"));
    assert!(!is_fact_key(&format!("{key}1")));
    assert!(is_fact_key(&format!("fact:memory:{}", "b".repeat(40))));
}

#[test]
fn whole_case_preserving_codes_and_precise_remote_excerpts() {
    let raw = "🧭编号ＡＢ-２４，另有 AB-241";
    assert_eq!(
        draft_codes("编号ＡB-２４，12kg 12-kg 12m² 2e-6")
            .into_iter()
            .collect::<Vec<_>>(),
        ["AB-24"]
    );
    assert!(quoted_codes(raw, 3, 8).contains("AB-24"));
    assert!(quoted_codes(raw, 3, 7).is_empty());
    assert!(quoted_codes(raw, 12, 17).is_empty());
    assert!(prior_codes("serial number is 12az").contains("12az"));
    assert!(conflicting_code_subject(
        "风铃展馆的门票编号是 AB-31。",
        &["河畔展馆的门票编号是 TR-96。"]
    ));
    assert!(!conflicting_code_subject(
        "风铃展馆的门票编号是 AB-31。",
        &["换为 TR-96。"]
    ));
    assert!(han_bigrams("青石桥", true).contains(&('青', '桥')));
    assert_eq!(object_query("青石桥的集合时间是几点？"), "青石桥 集合时间");
    let contact = "📌联系 user@example.org 在这里";
    assert_eq!(source_span(contact, 4, 8, true).unwrap(), "[redacted]");
    assert_eq!(source_span(contact, 4, 8, false).unwrap(), "user");
    assert_eq!(
        redact_for_egress("号码 +1 555 000 1234，网址 https://example.org/").unwrap(),
        "号码 [redacted]，网址 [redacted]"
    );
    assert_eq!(
        source_span("合成内容 密码=unsafe", 0, 2, true)
            .unwrap_err()
            .0,
        "unsafe_model_input"
    );
}
