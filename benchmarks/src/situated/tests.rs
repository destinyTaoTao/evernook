use super::{profile_use, rows, run, summary};
use evernook_storage::Result;
use serde_json::{Value, json};

#[test]
fn isolated_pairs_keep_revised_venues_current_and_restore_only_the_requested_quote() -> Result<()> {
    let data = rows(None)?;
    assert_eq!(data.len(), 18);
    for (i, pair) in data.chunks(2).enumerate() {
        let current = &pair[i % 2];
        let oracle = &pair[1 - i % 2];
        assert_eq!(current["arm"], "current");
        assert_eq!(oracle["arm"], "oracle");
        assert_eq!(current["question"], oracle["question"]);
        assert_eq!(current["current_recall_ms"], oracle["current_recall_ms"]);
        assert_eq!(oracle["exact_original"], true);
        if current["kind"] == "direct" && current["scene"] != "venue" {
            assert_eq!(current["exact_original"], true);
        }
        for row in pair {
            assert!(row.get("answer").is_none());
            assert!(!row.to_string().contains("薄荷色旋钮"));
            assert!(!row.to_string().contains("栗色旋钮"));
            assert!(row["prompt_bytes"].as_u64().unwrap() > 0);
        }
        if current["scene"] == "venue" {
            assert!(!current["memory"].to_string().contains("东门"));
            let expected = if current["kind"] == "history" {
                "集合地点原定在东门。"
            } else {
                "安排刚变了，集合地点现在改为西门。"
            };
            assert!(
                oracle["memory"]["evidence"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["text"] == expected)
            );
        }
    }
    let stats = summary(&data)?;
    assert_eq!(stats["probes"], 9);
    assert_eq!(stats["oracle"]["exact_original"], 9);
    assert_eq!(stats["current"]["by_kind"]["situated"]["n"], 3);
    assert_eq!(stats["context_budget_bytes"], 8192);
    eprintln!("offline situated {stats}");
    Ok(())
}

#[test]
fn probe_selection_keeps_original_order_and_requires_opt_in_for_selection() -> Result<()> {
    let subset = rows(Some("demo/situated"))?;
    assert_eq!(subset.len(), 2);
    assert_eq!(subset[0]["arm"], "oracle");
    assert_eq!(subset[1]["arm"], "current");
    assert_eq!(summary(&subset)?["probes"], 1);
    assert!(rows(Some("unknown")).is_err());
    assert!(run(None, None, true).is_err());
    Ok(())
}

#[test]
fn profile_use_exercises_each_host_path_without_generating_answers() -> Result<()> {
    let output = profile_use(None, None, 1, None)?;
    assert_eq!(output.len(), 10);
    let manifest = &output[0];
    assert_eq!(manifest["type"], "manifest");
    assert_eq!(manifest["online"], false);
    assert!(manifest["dsh_version"].is_null());
    assert_eq!(
        manifest["prompt_instructions_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    let mut exact = 0;
    for (i, row) in output[1..].iter().enumerate() {
        let probe = &manifest["probes"][i / 3];
        assert_eq!(probe["name"], row["probe"]);
        assert_eq!(probe["arms"][i % 3], row["arm"]);
        assert!(row.get("error").is_none(), "{row}");
        assert!(
            row["answer"].is_null() && row["usage"].is_null() && row["generation_ms"].is_null()
        );
        assert!(row["bundle_bytes"].as_u64().unwrap() <= 8192);
        match row["arm"].as_str().unwrap() {
            "no_recall" => {
                assert_eq!(row["memory"], json!({}));
                assert_eq!(row["bundle_bytes"], 2);
                assert_eq!(row["original_in_input"], false);
                assert_eq!(row["profile_in_input"], false);
            }
            "oracle" => assert_eq!(row["original_in_input"], true),
            "current" => {
                assert_eq!(row["profile_in_input"], true);
                assert_eq!(row["oracle_injected"], false);
                assert!(
                    !row["memory"]
                        .to_string()
                        .contains(probe["question"].as_str().unwrap())
                );
                if row["original_in_input"] == true {
                    exact += 1;
                }
            }
            _ => panic!("unexpected arm"),
        }
    }
    assert_eq!(exact, 2);
    eprintln!("offline profile current exact {exact}/3");
    Ok(())
}

#[test]
fn profile_filters_and_repeats_are_validated_independently() -> Result<()> {
    let selected = profile_use(Some("implicit"), Some("no_recall"), 2, None)?;
    assert_eq!(selected.len(), 3);
    assert_eq!(selected[0]["repeats"], 2);
    assert_eq!(selected[1]["attempt"], 1);
    assert_eq!(selected[2]["attempt"], 2);
    for (probe, arm, repeats) in [
        (Some("bad"), None, 1),
        (None, Some("unknown"), 1),
        (None, None, 0),
    ] {
        assert!(profile_use(probe, arm, repeats, None).is_err());
    }
    Ok(())
}

#[test]
fn summary_counts_each_query_once_and_rejects_nonpaired_or_inconsistent_rows() -> Result<()> {
    let row = |scene: &str, arm: &str, ms: f64, size: u64, hit: bool| {
        json!({
            "scene":scene,"kind":"direct","arm":arm,"current_recall_ms":ms,"exact_original":hit,"prompt_bytes":size
        })
    };
    let data = [
        row("demo", "current", 1.5, 101, false),
        row("demo", "oracle", 1.5, 123, true),
        row("venue", "oracle", 2.0, 100, true),
        row("venue", "current", 2.0, 98, true),
    ];
    let report = summary(&data)?;
    assert_eq!(
        report["current_recall_ms"],
        json!({"p50":1.5,"p95":2.0,"max":2.0})
    );
    assert_eq!(
        report["current"]["prompt_bytes"],
        json!({"p50":98,"p95":101,"max":101})
    );
    assert_eq!(report["current"]["exact_original"], 1);
    assert!(summary(&data[..3]).is_err());
    assert!(summary(&[data[0].clone(), data[0].clone()]).is_err());
    for (key, value) in [
        ("current_recall_ms", json!(2)),
        ("exact_original", json!("yes")),
        ("arm", json!("linked")),
        ("prompt_bytes", json!(-1)),
    ] {
        let mut wrong = data[..2].to_owned();
        wrong[1][key] = value;
        assert!(summary(&wrong).is_err());
    }
    Ok(())
}

fn reply(text: &str) -> super::HeadlessReply {
    super::HeadlessReply {
        text: text.to_owned(),
        usage: Some((10, 2)),
    }
}

#[test]
fn linked_selector_sees_only_current_summaries_and_can_supply_one_authorized_original() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let probe = &super::probes()[1];
    let calls = std::cell::Cell::new(0);
    let generate = |prompt: &str| {
        calls.set(calls.get() + 1);
        assert!(!prompt.contains(probe.rubric));
        for marker in ["东门", "薄荷色旋钮", "栗色旋钮"] {
            assert!(!prompt.contains(marker));
        }
        let data: Value = super::payload(prompt)?;
        if calls.get() == 1 {
            assert_eq!(data["question"], probe.question);
            let options = data["options"].as_array().unwrap();
            assert!(options.len() <= 8);
            for item in options {
                assert_eq!(item.as_object().unwrap().len(), 3);
                assert!(
                    item["number"].is_u64() && item["text"].is_string() && item["kind"].is_string()
                );
            }
            let selected = options
                .iter()
                .find(|item| item["text"] == "待办：一起做演示彩排。")
                .unwrap();
            return Ok(reply(&selected["number"].to_string()));
        }
        assert_eq!(data["current_question"], probe.question);
        assert!(super::has_quote(
            &data["memory"],
            "演示彩排时只看开场，只挑一个最要紧的问题。"
        ));
        Ok(reply("合成回复。"))
    };
    let rows = super::prepare(&temp.path().join("linked"), 1, probe, Some(&generate), true)?;
    assert_eq!(calls.get(), 2);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["answer"], "合成回复。");
    assert_eq!(rows[0]["answer_usage"], rows[0]["selector_usage"]);
    assert_eq!(rows[0]["answer_usage"]["input_tokens"], 10);
    assert_eq!(summary(&rows)?["linked"]["exact_original"], 1);
    Ok(())
}

#[test]
fn failed_or_invalid_selector_preserves_current_input_and_keeps_credentials_out_of_rows()
-> Result<()> {
    let temp = tempfile::tempdir()?;
    let probes = super::probes();
    for (scene, expected) in [("demo", true), ("venue", false)] {
        let probe = probes
            .iter()
            .find(|p| p.scene == scene && p.kind == "situated")
            .unwrap();
        let ledger = super::Ledger::create(temp.path().join(scene))?;
        let (_, quote) = super::fixtures::seed(&ledger, probe.source)?;
        let reader = ledger.pair("synthetic-host", &["recall"])?;
        let current = super::rpc(
            &ledger,
            &reader,
            "context",
            &json!({"query":probe.question,"budget":super::BUDGET,"egress":true}),
        )?;
        assert_eq!(super::has_quote(&current, quote), expected);
        for (index, (choice, reason)) in [
            ("0", None),
            ("1,2", Some("invalid_choice")),
            ("password=synthetic-demo", Some("unsafe_model_input")),
            ("", Some("dsh_turn_failed")),
        ]
        .into_iter()
        .enumerate()
        {
            let generate = |prompt: &str| {
                if prompt.starts_with("Select ") {
                    if choice.is_empty() {
                        return Err("dsh_turn_failed".into());
                    }
                    return Ok(reply(choice));
                }
                Ok(reply("password=synthetic-demo"))
            };
            // Compare the complete packet, including IDs and timestamps, on the
            // same ledger. A failed selection must neither add nor drop a quote.
            let mut details = json!({});
            let fallback = super::linked::select(
                &ledger,
                &reader,
                probe.question,
                current.clone(),
                &generate,
                &mut details,
            )?;
            assert_eq!(fallback, current);
            assert_eq!(details["selector_error"].as_str(), reason);
            assert!(!details.to_string().contains("synthetic-demo"));
            let rows = super::prepare(
                &temp.path().join(format!("{scene}-{index}")),
                1,
                probe,
                Some(&generate),
                true,
            )?;
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row["arm"], "linked");
            assert_eq!(row["exact_original"], expected);
            assert_eq!(row["selector_error"].as_str(), reason);
            assert_eq!(row["answer_error"], "unsafe_model_input");
            assert!(!row.to_string().contains("synthetic-demo"));
        }
    }
    Ok(())
}

#[test]
fn profile_error_keeps_other_attempts_and_only_the_oracle_repairs_missing_sources() -> Result<()> {
    let too_large = json!({"padding":"宽".repeat(2800)});
    let calls = std::cell::Cell::new(0);
    let generate = |prompt: &str| {
        calls.set(calls.get() + 1);
        let input = super::payload(prompt)?;
        assert!(!prompt.contains("rubric"));
        if calls.get() == 1 {
            super::verify_budget(&too_large)?;
        }
        assert!(!input["memory"].to_string().contains("合成回复。"));
        Ok(reply("合成回复。"))
    };
    let rows = super::profile::evaluate(Some("topic_switch"), None, 1, Some(&generate))?;
    assert_eq!(calls.get(), 3);
    assert_eq!(rows[1]["arm"], "no_recall");
    assert_eq!(rows[1]["error"], "context_budget_exceeded");
    assert!(rows[1]["answer"].is_null());
    assert_eq!(rows[2]["oracle_injected"], true);
    assert_eq!(rows[2]["original_in_input"], true);
    assert_eq!(rows[3]["original_in_input"], false);
    for row in &rows[2..] {
        assert!(row.get("error").is_none());
        assert_eq!(row["answer"], "合成回复。");
        assert_eq!(row["profile_in_input"], true);
        assert_eq!(row["usage"], json!({"input_tokens":10,"output_tokens":2}));
    }
    Ok(())
}

#[test]
fn the_two_additional_profile_controls_require_an_explicit_probe_name() -> Result<()> {
    for name in ["implicit_reworded", "requested_expansion"] {
        let rows = profile_use(Some(name), Some("current"), 1, None)?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["probe"], name);
        assert_eq!(rows[1]["original_in_input"], true);
        assert_eq!(rows[1]["profile_in_input"], true);
    }
    Ok(())
}

#[test]
fn generation_failure_keeps_both_validated_inputs_and_other_answer() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let probe = &super::probes()[1];
    let calls = std::cell::Cell::new(0);
    let generate = |prompt: &str| {
        calls.set(calls.get() + 1);
        let payload = super::payload(prompt)?;
        assert_eq!(payload["current_question"], probe.question);
        assert!(!prompt.contains(probe.rubric));
        if calls.get() == 1 {
            return Err("dsh_turn_not_completed".into());
        }
        Ok(super::HeadlessReply {
            text: "合成回复。".into(),
            usage: None,
        })
    };
    let rows = super::prepare(
        &temp.path().join("paired"),
        1,
        probe,
        Some(&generate),
        false,
    )?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["arm"], "oracle");
    assert_eq!(rows[0]["answer_error"], "dsh_turn_not_completed");
    assert!(rows[0]["generation_ms"].is_number());
    assert_eq!(rows[1]["arm"], "current");
    assert_eq!(rows[1]["answer"], "合成回复。");
    assert_eq!(
        rows[1]["answer_usage"],
        json!({"input_tokens":null,"output_tokens":null})
    );
    assert_eq!(summary(&rows)?["probes"], 1);
    Ok(())
}
#[test]
fn host_turn_retrieves_a_previous_fact_only_for_the_history_question() -> Result<()> {
    let data = super::host_turns(None, None)?;
    assert_eq!(data.len(), 9);
    for row in &data {
        assert_eq!(row["arm"], "host");
        assert_eq!(row["context_reads"], 1);
        let history = row["scene"] == "venue" && row["kind"] == "history";
        let memory = &row["memory"];
        assert_eq!(row["previous_reads"], u8::from(history));
        assert_eq!(memory.to_string().contains("东门"), history);
        assert!(!memory.to_string().contains("集合地点原定在东门。"));
        assert!(!row.to_string().contains("薄荷色旋钮"));
        assert!(!row.to_string().contains("栗色旋钮"));
        assert!(row.get("answer").is_none());
        assert!(row.get("answer_error").is_none());
        if row["scene"] == "venue" {
            assert!(memory.to_string().contains("西门"));
            assert_eq!(
                memory["memories"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|fact| fact["historical"] == true && fact["text"] == "集合地点在东门。"),
                history
            );
        }
    }
    Ok(())
}
