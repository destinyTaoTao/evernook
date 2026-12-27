use super::replay;
use evernook_storage::Result;
use serde_json::{Value, json};

fn sources() -> [(String, u32, Vec<Value>); 4] {
    [
        ("baseline", 1),
        ("baseline", 2),
        ("candidate", 1),
        ("candidate", 2),
    ]
    .map(|(name, n)| (name.to_owned(), n, vec![]))
}

fn events(case: &str, id: &str, input: Value, result: &str) -> [Value; 2] {
    [
        json!({"case":case,"phase":"followup","type":"tool_call","tool":"mcp__evernook__recall",
      "callId":id,"input":input}),
        json!({"case":case,"phase":"followup","type":"tool_result","status":"completed",
        "callId":id,"result":result}),
    ]
}

#[test]
fn replays_queries_in_fixture_order_and_scores_observed_text_separately() -> Result<()> {
    let mut logs = sources();
    let query =
        json!({"query":"枫桥乐团 合练 集合点","deep":true,"format":"markdown","budget":16384});
    let rows = &mut logs[0].2;
    rows.extend(events(
        "history",
        "reused",
        json!({"query":"木棉排练 集合点"}),
        "林台 M42",
    ));
    let [missing, mut setup] = events("change", "missing", query.clone(), "南院 R82");
    setup["phase"] = json!("setup");
    rows.extend([missing, setup]);
    rows.extend(events("change", "reused", query.clone(), "东坪 K17"));
    rows.extend(events("updated", "direct", query.clone(), ""));
    let [mut fact, reply] = events("history", "read", json!({"slot":"previous"}), "林台 M42");
    fact["tool"] = json!("mcp__evernook__read_fact");
    rows.extend([fact, reply]);
    logs[3].2.extend(events(
        "change",
        "reused",
        json!({"query":"枫桥乐团合练集合点",
        "topic":"未知测试主题"}),
        "南院 R82",
    ));
    let out = replay(&logs)?;
    assert_eq!(out.len(), 3);
    assert_eq!(
        out[0],
        json!({"source":"baseline","case":"change","attempt":1,"number":2,
        "query":query,"actual":[false,["K17","东坪"]],"replay":[true,[]]})
    );
    assert_eq!(out[1]["source"], "candidate");
    assert_eq!(out[1]["attempt"], 2);
    assert_eq!(out[1]["number"], 1);
    assert_eq!(out[1]["actual"], json!([true, []]));
    assert_eq!(out[1]["replay"], json!([false, []]));
    assert_eq!(out[2]["case"], "history");
    assert_eq!(out[2]["actual"], json!([false, []]));
    assert_eq!(out[2]["replay"], json!([true, []]));
    Ok(())
}

#[test]
fn rejects_unknown_sources_and_unsafe_or_non_mcp_arguments() {
    let mut logs = sources();
    assert_eq!(replay(&logs[..3]).unwrap_err().0, "invalid_replay_log");
    logs[3].0 = "baseline".into();
    assert_eq!(replay(&logs).unwrap_err().0, "invalid_replay_log");
    logs[3].0 = "candidate".into();
    for input in [
        json!({"query":"合成","egress":false}),
        json!({"query":"合成","matched_profiles":false}),
        json!({"query":"合成","remote_embedding":true}),
        json!({"query":"合成","exclude_evidence":"hidden"}),
        json!({"query":"合成","deep":1}),
        json!({"query":"合成","topic":false}),
        json!({"query":"合成","budget":511}),
        json!({"query":"合成","budget":65537}),
        json!({"query":"合成","format":"raw"}),
        json!({"query":null}),
        json!({}),
    ] {
        logs[0].2 = events("change", "x", input, "").into();
        assert_eq!(replay(&logs).unwrap_err().0, "invalid_arguments");
    }
    logs[0].2 = events("change", "x", json!({"query":"password=synthetic"}), "").into();
    assert_eq!(replay(&logs).unwrap_err().0, "unsafe_query");
}

#[test]
fn either_label_text_counts_but_targetless_cases_keep_null() -> Result<()> {
    let mut logs = sources();
    let labels = crate::quality::metadata()["preferences"]["labels"].clone();
    for (i, label) in labels.as_array().unwrap().iter().enumerate() {
        logs[i].2.extend(events(
            "labels",
            "l",
            json!({"query":"展览标签 校对 排序 约定 作品标题顺序"}),
            label.as_str().unwrap(),
        ));
    }
    logs[3].2.extend(events(
        "pending",
        "p",
        json!({"query":"青禾画册 交稿 后缀 文件命名"}),
        "_N8V _Q4P",
    ));
    let out = replay(&logs)?;
    assert_eq!(out.len(), 3);
    assert_eq!(out[0]["actual"], json!([null, ["_Q4P", "_N8V"]]));
    assert_eq!(out[0]["replay"], json!([null, []]));
    for row in &out[1..] {
        assert_eq!(row["actual"], json!([true, []]));
        assert_eq!(row["replay"], json!([true, []]));
    }
    Ok(())
}
