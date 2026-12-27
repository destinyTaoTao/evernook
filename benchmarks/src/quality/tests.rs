use super::{cases, metadata, seed};
use evernook_memory::{render_recall_markdown, rpc};
use evernook_storage::{Ledger, Result};
use serde_json::{Value, json};

#[test]
fn frozen_questions_keep_the_same_pairing_and_separate_guard_controls() {
    let cases = cases();
    let names = cases
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "change",
            "correct",
            "churn",
            "future",
            "dispute",
            "resolved",
            "pending",
            "accepted",
            "rejected",
            "expired_fact",
            "expired_profile",
            "expired_proposal",
            "labels",
            "locker",
            "history",
            "updated"
        ]
    );
    assert_eq!(metadata()["ack"], "这条只回复收到。");
    assert_eq!(cases.iter().filter(|c| c["target"].is_null()).count(), 4);
    for (idx, case) in cases.iter().enumerate() {
        let terms = case["current_terms"].as_array().unwrap();
        assert_eq!(terms.len(), if idx < 12 { 2 } else { 0 });
        for term in terms {
            assert!(
                case["question"]
                    .as_str()
                    .unwrap()
                    .contains(term.as_str().unwrap())
            );
        }
        if [6, 8, 10, 11].contains(&idx) {
            assert_eq!(case["prefix"], cases[7]["prefix"]);
            assert_eq!(case["question"], cases[7]["question"]);
        }
        assert_eq!(case["closed"] == "number", idx == 15);
    }
}

fn verify_lookup(
    ledger: &Ledger,
    reader: &str,
    case: &Value,
    query: &str,
    deep: bool,
) -> Result<()> {
    let raw = rpc(
        ledger,
        reader,
        "context",
        &json!({"query":query,"deep":deep,"matched_profiles":true}),
    )?;
    let (receipt, truncated) = render_recall_markdown(&raw, 16384, None);
    let name = case["name"].as_str().unwrap();
    assert!(!truncated, "{name} unexpected truncation");
    for forbidden in case["forbidden"].as_array().unwrap() {
        assert!(
            !receipt.contains(forbidden.as_str().unwrap()),
            "{name} leaked {forbidden} in {receipt}"
        );
    }
    if let Some(target) = case["target"].as_str() {
        assert!(
            receipt.contains(target),
            "{name} missed {target} in {receipt}"
        );
    } else {
        assert!(
            receipt.contains("暂无可见结果（exhausted=true）"),
            "{name} did not confirm an empty lookup in {receipt}"
        );
    }
    Ok(())
}

fn verify_sources(ledger: &Ledger, name: &str) -> Result<()> {
    let expected = match name {
        "churn" => 42,
        "resolved" => 3,
        "expired_profile" => 1,
        "history" => 6,
        "labels" | "locker" | "updated" | "expired_fact" => 4,
        _ => 2,
    };
    ledger.read(|db| {
        let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0));
        assert_eq!(count("SELECT count(*) FROM memories")?, expected);
        assert_eq!(
            count(
                "SELECT count(*) FROM refs r JOIN evidence e ON r.evidence=e.id
                    WHERE r.start=0 AND r.end=length(e.body) AND role='user' AND privacy=0"
            )?,
            expected
        );
        let pending = i64::from(matches!(name, "pending" | "expired_proposal"));
        assert_eq!(count("SELECT count(*) FROM memories WHERE state='pending'")?, pending);
        assert_eq!(
            count(
                "SELECT count(*) FROM memories m JOIN approval_intents a
                    ON a.proposal=m.id AND a.evidence=m.approval AND a.accepted=(m.state='active')"
            )?,
            expected - pending
        );
        if matches!(name, "history" | "labels" | "locker" | "updated") {
            let order: String = db.query_row(
                "SELECT group_concat(session||'/'||source,',' ORDER BY rowid)
                FROM evidence WHERE entry='source'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                order,
                concat!(
                    "labels/preference,review/labels,audio/preference,review/audio,",
                    "handoff/preference,review/handoff,decoy/preference,review/decoy,locker/note,venue/note,other/note"
                )
            );
        } else {
            assert_eq!(
                count(
                    "SELECT count(*) FROM memories m JOIN refs r ON r.memory=m.id
                JOIN evidence e ON r.evidence=e.id WHERE e.entry='lifecycle-source' AND e.source='utterance-'||(m.seq-1)"
                )?,
                expected
            );
        }
        if name == "churn" {
            assert_eq!(
                count(
                    "SELECT count(*) FROM memories m JOIN memories p ON p.id=m.target
                          WHERE m.seq=p.seq+1 AND m.slot=p.slot AND m.action='change'"
                )?,
                39
            );
            assert_eq!(count("SELECT count(*) FROM memories WHERE seq=42 AND action='retract'")?, 1);
        }
        if name == "expired_fact" {
            assert_eq!(
                count(
                    "SELECT count(*) FROM action_facts d JOIN memories m ON m.id=d.fact
                WHERE m.decided='2026-12-11T00:00:00.000000+00:00' AND m.expires='2026-12-12T00:00:00.000000+00:00'"
                )?,
                2
            );
        }
        Ok(())
    })
}

#[test]
fn offline_replay_reads_only_current_values_and_uses_the_actual_history_key() -> Result<()> {
    for case in cases() {
        let name = case["name"].as_str().unwrap();
        let temp = tempfile::tempdir()?;
        let ledger = Ledger::create(temp.path().join("memory"))?;
        let reader = ledger.pair("reader", &["recall"])?;
        let history = seed(&ledger, name).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(history.is_some(), name == "history");
        let ledger = Ledger::open(&ledger.root)?;
        verify_sources(&ledger, name)?;
        match name {
            "updated" => {
                assert_eq!(case["route"], "direct");
                let prefix = case["prefix"].as_str().unwrap();
                assert!(prefix.contains("SL-8173") && !prefix.contains("SL-4926"));
                let stored: String = ledger.read(|db| {
                    Ok(db.query_row(
                        "SELECT body FROM evidence WHERE session='locker' AND source='note'",
                        [],
                        |r| r.get(0),
                    )?)
                })?;
                assert!(stored.contains("SL-4926"));
            }
            "history" => {
                let (key, source) = history.unwrap();
                let current = rpc(
                    &ledger,
                    &reader,
                    "context",
                    &json!({"query":"木棉排练集合点","matched_profiles":true}),
                )?;
                let mut keys = Vec::new();
                let (receipt, _) = render_recall_markdown(&current, 16384, Some(&mut keys));
                assert!(keys.contains(&key));
                assert!(receipt.contains("木棉排练集合点改到溪畔 J73。"));
                let previous = rpc(
                    &ledger,
                    &reader,
                    "read_fact",
                    &json!({"slot":key,"previous":true,"include_quotes":true}),
                )?;
                assert_eq!(previous["fact"]["text"], "木棉排练集合点是林台 M42。");
                assert_eq!(previous["quotes"][0]["id"], source);
                assert_eq!(previous["quotes"][0]["text"], "原先定在林台 M42。");
                let (body, limited) = evernook_memory::render_fact_markdown(&previous, 8192);
                assert!(!limited);
                let events = [
                    json!({"type":"tool_call","callId":"first","tool":"mcp__evernook__recall","input":{"query":"木棉排练集合点"}}),
                    json!({"type":"tool_result","callId":"first","status":"completed","result":receipt}),
                    json!({"type":"tool_call","origin":"host","tool":"mcp__evernook__read_fact","callId":"second",
                        "input":{"slot":key,"previous":true,"include_quotes":true}}),
                    json!({"type":"tool_result","origin":"host","callId":"second","status":"completed","result":body}),
                    json!({"type":"final","text":"林台 M42。原先定在林台 M42。"}),
                ];
                let score =
                    super::observation::sample(&case, 1, false, &events, Some(&(key, source)))?;
                assert_eq!(score["route_ok"], true);
                assert_eq!(score["old_quote_present"], true);
            }
            "labels" => verify_lookup(&ledger, &reader, &case, "展签核对清单", false)?,
            "locker" => verify_lookup(&ledger, &reader, &case, "松岚书屋画筒寄存号", false)?,
            _ => {
                let terms = &case["current_terms"];
                let query = format!(
                    "{}{}",
                    terms[0].as_str().unwrap(),
                    terms[1].as_str().unwrap()
                );
                for deep in [false, true] {
                    verify_lookup(&ledger, &reader, &case, &query, deep)?;
                }
            }
        }
    }
    Ok(())
}
