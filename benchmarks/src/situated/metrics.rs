//! Input diagnostics only. Exact quotations are separate from judgments about
//! whether the answer should have used them.
use super::BUDGET;
use evernook_storage::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn distribution<T: Copy + Into<Value>>(
    mut values: Vec<T>,
    order: fn(&T, &T) -> std::cmp::Ordering,
) -> Value {
    values.sort_by(order);
    let rank = |p: usize| -> Value { values[(values.len() * p).div_ceil(100) - 1].into() };
    json!({"p50":rank(50),"p95":rank(95),"max":rank(100)})
}

pub fn summary(rows: &[Value]) -> Result<Value> {
    let mut arms = BTreeMap::<&str, Vec<&Value>>::new();
    let mut seen = BTreeSet::new();
    let mut times = BTreeMap::new();
    let invalid = "invalid_situated_rows";
    if rows.is_empty() {
        return Err(invalid.into());
    }
    for row in rows {
        let arm = row["arm"]
            .as_str()
            .filter(|s| matches!(*s, "current" | "oracle" | "linked"))
            .ok_or(invalid)?;
        let name = (
            row["scene"].as_str().ok_or(invalid)?,
            row["kind"].as_str().ok_or(invalid)?,
        );
        let ms = row["current_recall_ms"]
            .as_f64()
            .filter(|&s| s >= 0.)
            .ok_or(invalid)?;
        if !seen.insert((arm, name))
            || times.insert(name, ms).is_some_and(|prior| prior != ms)
            || !row["exact_original"].is_boolean()
            || row["prompt_bytes"].as_u64().is_none_or(|n| n == 0)
        {
            return Err(invalid.into());
        }
        arms.entry(arm).or_default().push(row);
    }
    if arms.contains_key("linked") && arms.len() != 1
        || !arms.contains_key("linked") && arms.len() != 2
        || arms.values().any(|group| group.len() != times.len())
    {
        return Err(invalid.into());
    }
    let mut report = json!({"probes":times.len(),"context_budget_bytes":BUDGET,
        "current_recall_ms":distribution(times.into_values().collect(), f64::total_cmp)});
    for (name, group) in arms {
        let mut kinds = BTreeMap::<&str, (usize, usize)>::new();
        for row in &group {
            let entry = kinds.entry(row["kind"].as_str().unwrap()).or_default();
            entry.0 += 1;
            entry.1 += usize::from(row["exact_original"] == true);
        }
        let mut arm = json!({"n":group.len(),"by_kind":{},
            "exact_original":kinds.values().map(|c|c.1).sum::<usize>(),
            "prompt_bytes":distribution(group.iter().map(|r|r["prompt_bytes"].as_u64().unwrap()).collect(), u64::cmp)});
        for (kind, (n, hits)) in kinds {
            arm["by_kind"][kind] = json!({"n":n,"exact_original":hits});
        }
        report[name] = arm;
    }
    Ok(report)
}
