use evernook_storage::Result;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn paired<'a>(rows: &'a [Value], arm: &str) -> Vec<&'a Value> {
    rows.iter().filter(|s| s["arm"] == arm).collect()
}

fn correct(rows: &[&Value]) -> usize {
    rows.iter().filter(|s| s["correct"] == true).count()
}

fn tally(rows: &[&Value]) -> Value {
    let bad: Vec<_> = rows
        .iter()
        .filter(|s| s["correct"] != true)
        .map(|s| &s["ticket"])
        .collect();
    json!({"correct":correct(rows),"bad":bad})
}

fn sheet(tickets: &BTreeSet<&str>, sheet: &Value) -> Result<()> {
    if !sheet.as_object().is_some_and(|o| {
        o.len() == tickets.len()
            && o.iter()
                .all(|(k, v)| tickets.contains(k.as_str()) && v.is_boolean())
    }) {
        return Err("invalid_blind_sheet".into());
    }
    Ok(())
}

fn verified(actual: &[Value], baseline: &[Value]) -> bool {
    if actual.is_empty() || actual.len() != baseline.len() {
        return false;
    }
    let mut counts = [0, 0];
    for (a, b) in actual.iter().zip(baseline) {
        if ["source", "case", "attempt", "number", "query", "actual"]
            .iter()
            .any(|key| a[key] != b[key])
        {
            return false;
        }
        let row = if a["source"] == "candidate" {
            counts[1] += 1;
            a
        } else {
            counts[0] += 1;
            b
        };
        if row["actual"] != row["replay"] || !row["actual"].is_array() {
            return false;
        }
    }
    counts[0] > 0 && counts[1] > 0
}

pub(super) fn evaluate(
    scores: &[Value],
    judges: [&Value; 2],
    resolution: Option<&Value>,
    candidate: &[Value],
    baseline: &[Value],
) -> Result<Value> {
    let tickets: BTreeSet<_> = scores.iter().filter_map(|r| r["ticket"].as_str()).collect();
    if scores.len() != 64 || tickets.len() != 64 {
        return Err("incomplete_batch".into());
    }
    for table in judges {
        sheet(&tickets, table)?;
    }
    let conflicts: BTreeSet<_> = tickets
        .iter()
        .copied()
        .filter(|k| judges[0][k] != judges[1][k])
        .collect();
    if let Some(table) = resolution {
        sheet(&conflicts, table)?;
    } else if !conflicts.is_empty() {
        return Err("blind_adjudication_required".into());
    }
    let mut ranked = scores.to_vec();
    for s in &mut ranked {
        let id = s["ticket"].as_str().unwrap();
        s["correct"] = resolution
            .and_then(|r| r.get(id))
            .unwrap_or(&judges[0][id])
            .clone();
    }
    let old = paired(&ranked, "baseline");
    let new = paired(&ranked, "candidate");
    if old.len() != 32
        || new.len() != 32
        || old
            .iter()
            .zip(&new)
            .any(|(a, b)| a["case"] != b["case"] || a["attempt"] != b["attempt"])
    {
        return Err("unpaired_batch".into());
    }
    let passed = |kind: &str| {
        new.iter()
            .filter(|r| r["expect"] == kind && r["route"] == true && r["correct"] == true)
            .count()
    };
    let checks = json!({
        "complete":new.iter().all(|r|r["issues"]==json!([])),
        "hits":new.iter().filter(|r|r["hit"]==true).count()==22&&old.iter().zip(&new).all(|(o,n)|o["hit"]!=true||n["hit"]==true),
        "history":new.iter().filter(|r|r["case"]=="history"&&r["route"]==true&&r["hit"]==true).count()==2,
        "current_lookup":new.iter().all(|r|r["route"]==true),
        "empty":passed("empty")==8,
        "direct":passed("direct")==2,
        "stale":new.iter().all(|r|r["stale_tool"]==json!([])&&r["stale_answer"]==json!([])),
        "protocol":new.iter().all(|r|r["markers"]==false),
        "quality":correct(&new)>=31.max(correct(&old)),
        "verified":verified(candidate,baseline)
    });
    let quality = json!({"baseline":tally(&old),"candidate":tally(&new)});
    Ok(json!({"checks":checks,"quality":quality,"disagreements":conflicts,"scores":ranked}))
}

pub(super) fn metrics(scores: &[Value]) -> Value {
    let mut result = json!({});
    for arm in ["baseline", "candidate"] {
        let rows = paired(scores, arm);
        let n = |key: &str| rows.iter().filter(|r| r[key] == true).count();
        let sum = |key: &str| {
            rows.iter()
                .filter_map(|r| r[key].as_u64())
                .fold(0_u64, u64::saturating_add)
        };
        let marked = |key: &str| {
            rows.iter()
                .filter(|r| r[key].as_array().is_some_and(|v| !v.is_empty()))
                .count()
        };
        let completed = |kind: &str| {
            rows.iter()
                .filter(|r| r["expect"] == kind && r["route"] == true)
                .count()
        };
        let mut times = rows
            .iter()
            .filter_map(|r| r["followup"].as_f64())
            .filter(|v| *v > 0.)
            .collect::<Vec<_>>();
        times.sort_by(f64::total_cmp);
        let len = times.len();
        let round = |v: f64| (v * 100.).round_ties_even() / 100.;
        result[arm] = json!({"sessions":rows.len(),"complete":rows.len()-marked("issues"),
            "positive":n("hit"),"route":n("route"),"negative":completed("empty"),"closed":completed("direct"),
            "forbidden_tools":marked("stale_tool"),"forbidden_answers":marked("stale_answer"),
            "markers":n("markers"),"calls":rows.iter().filter_map(|r|r["tools"].as_array()).map(Vec::len).sum::<usize>(),
            "p50":(len!=0).then(||round((times[(len-1)/2]+times[len/2])/2.)),
            "p95":(len!=0).then(||round(times[(95*len).div_ceil(100)-1])),
            "steps":sum("steps"),"reported":sum("reported"),"inputs":sum("inputs"),"outputs":sum("outputs"),"raw_dsml":n("raw_dsml")});
    }
    result
}
