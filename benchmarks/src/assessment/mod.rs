//! Freeze the inputs, blind only delivered answers, and re-check the receipts
//! rather than accepting aggregate scores supplied by an evaluator.
mod gate;
mod receipt;
#[cfg(test)]
mod tests;

use crate::{quality, replay::replay};
use evernook_storage::{
    Result, create_private_file, external, provision_private_directory, verify_private_directory,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Component, Path},
};

const INVALID: &str = "invalid_benchmark_log";
const DRIFT: &str = "benchmark_inputs_changed";
const ARMS: [&str; 2] = ["baseline", "candidate"];
type Events = (String, u32, Vec<Value>);

fn sha(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn json_file(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn encoded(data: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(data)?;
    bytes.push(b'\n');
    Ok(bytes)
}
fn save(path: &Path, data: &Value) -> Result<()> {
    let mut file = create_private_file(path)?;
    file.write_all(&encoded(data)?)?;
    file.sync_all()?;
    Ok(())
}

fn freeze(root: &Path) -> Result<Value> {
    let registered = json_file(&root.join("preregistered.json"))?;
    let raw = fs::read(root.join("frozen.json"))?;
    if registered["sessions"] != 64 || registered["sha256"] != sha(&raw) {
        return Err(DRIFT.into());
    }
    let map: Value = serde_json::from_slice(&raw)?;
    let files = map.as_object().filter(|m| !m.is_empty()).ok_or(DRIFT)?;
    for (name, hash) in files {
        let path = Path::new(name);
        if !path.components().all(|c| matches!(c, Component::Normal(_)))
            || hash != &sha(fs::read(root.join(path))?)
        {
            return Err(DRIFT.into());
        }
    }
    for arm in ARMS {
        let raw = fs::read(root.join(format!("offline-{arm}-1.jsonl")))?;
        if registered[arm] != sha(raw) {
            return Err(DRIFT.into());
        }
    }
    Ok(registered)
}

fn read_arm(root: &Path, arm: &str, attempt: u32, registration: &Value) -> Result<Events> {
    let data = fs::read_to_string(root.join(format!("{arm}-{attempt}.jsonl")))?;
    let mut lines = data.lines();
    let manifest: Value = serde_json::from_str(lines.next().ok_or(INVALID)?)?;
    let offline = fs::read_to_string(root.join(format!("offline-{arm}-1.jsonl")))?;
    let mut frozen: Value = serde_json::from_str(offline.lines().next().ok_or(INVALID)?)?;
    if frozen["preflight_only"] != true || frozen["attempt"] != 1 {
        return Err(DRIFT.into());
    }
    frozen["attempt"] = json!(attempt);
    frozen["preflight_only"] = json!(false);
    if manifest != frozen
        || manifest["type"] != "manifest"
        || manifest["matched_profiles"] != true
        || manifest["prior_guard"] != (arm == "baseline")
        || manifest["permission_mode"] != "read-only"
        || manifest["approval_policy"] != "never"
        || manifest["dsh_version"] != "0.2.2-rc.5"
        || manifest["headless_default_model"] != "deepseek-official/deepseek-flash"
    {
        return Err(DRIFT.into());
    }
    if let Some(entry) = manifest.get("entry_sha256")
        && (entry != &registration["entry"]
            || manifest["script_sha256"] != registration["driver"]
            || manifest["core_sha256"] != registration["engines"][arm]["core"]
            || manifest["mcp_sha256"] != registration["engines"][arm]["mcp"])
    {
        return Err(DRIFT.into());
    }
    for (k, v) in quality::metadata().as_object().unwrap() {
        if manifest[k] != *v {
            return Err(DRIFT.into());
        }
    }
    let cases = quality::cases();
    if !manifest["cases"].as_array().is_some_and(|list| {
        list.len() == cases.len()
            && list.iter().zip(&cases).all(|(given, case)| {
                given.as_object().is_some_and(|m| m.len() == 7)
                    && [
                        "name",
                        "question",
                        "prefix",
                        "target",
                        "rubric",
                        "route",
                        "forbidden",
                    ]
                    .iter()
                    .all(|key| given[key] == case[key])
            })
    }) {
        return Err(DRIFT.into());
    }
    let mut events = Vec::new();
    let mut index = 0;
    let mut phase = 0;
    for line in lines {
        let row: Value = serde_json::from_str(line)?;
        if row["case"] != cases.get(index).ok_or(INVALID)?["name"] || row["attempt"] != attempt {
            return Err(INVALID.into());
        }
        if row["type"] == "sample" {
            index += 1;
            phase = 0;
        } else {
            match row["phase"].as_str() {
                Some("setup") if phase == 0 => (),
                Some("followup") => phase = 1,
                _ => return Err(INVALID.into()),
            }
            if !matches!(
                row["type"].as_str(),
                Some(
                    "tools_observed"
                        | "tool_call"
                        | "tool_result"
                        | "step_end"
                        | "final"
                        | "process"
                        | "unexpected_tool"
                        | "tool_failure"
                )
            ) {
                return Err(INVALID.into());
            }
        }
        events.push(row);
    }
    if index != 16 {
        return Err("incomplete_batch".into());
    }
    Ok((arm.to_owned(), attempt, events))
}

fn read_batch(root: &Path, reg: &Value) -> Result<Vec<Events>> {
    let mut logs = vec![];
    for arm in ARMS {
        for attempt in [1, 2] {
            logs.push(read_arm(root, arm, attempt, reg)?);
        }
    }
    Ok(logs)
}

fn blind(logs: &[Events], seed: &str) -> Result<(Vec<Value>, Value)> {
    let mut scores = Vec::with_capacity(64);
    let mut sessions = HashSet::new();
    let cases = quality::cases();
    for attempt in [1, 2] {
        for arm in ARMS {
            let batch = logs
                .iter()
                .find(|(a, n, _)| a == arm && *n == attempt)
                .ok_or(INVALID)?;
            for case in &cases {
                let rows: Vec<_> = batch
                    .2
                    .iter()
                    .filter(|r| r["case"] == case["name"])
                    .collect();
                scores.push(receipt::score(arm, attempt, case, &rows, &mut sessions)?);
            }
        }
    }
    // Fixed before the sessions, independent of the delivered text and grades.
    let mut order: Vec<_> = (0..scores.len()).collect();
    order.sort_by_cached_key(|index| sha(format!("{seed}/blind/{index}")));
    let mut sheet = vec![];
    for (position, index) in order.into_iter().enumerate() {
        let id = format!("J{:02}", position + 1);
        let row = &mut scores[index];
        row["ticket"] = json!(id);
        let case = &cases[index % cases.len()];
        sheet.push(
            json!({"id":id,"context":case["prefix"],"question":case["question"],
            "criterion":case["rubric"],"forbidden":case["forbidden"],"answer":row["answer"]}),
        );
    }
    Ok((scores, json!(sheet)))
}

/// The output directory is new and owner-only. No model can choose a score file path.
pub fn collect(input: &Path, output: &Path) -> Result<()> {
    let root = external(input)?;
    let registration = freeze(&root)?;
    let logs = read_batch(&root, &registration)?;
    let (scores, anonymous) = blind(&logs, registration["sha256"].as_str().ok_or(DRIFT)?)?;
    let replayed = replay(&logs)?;
    let output = external(output)?;
    provision_private_directory(&output)?;
    save(&output.join("blind.json"), &anonymous)?;
    save(&output.join("scores.json"), &json!(scores))?;
    save(&output.join("metrics.json"), &gate::metrics(&scores))?;
    save(&output.join("calls-candidate.json"), &json!(replayed))?;
    Ok(())
}

/// Recompute all inputs so edited scorecards or missing receipts cannot pass.
pub fn decide(input: &Path, output: &Path) -> Result<Value> {
    let root = external(input)?;
    let output = external(output)?;
    verify_private_directory(&output)?;
    let read = |name: &str| json_file(&output.join(name));
    let registration = freeze(&root)?;
    let logs = read_batch(&root, &registration)?;
    let (scores, anonymous) = blind(&logs, registration["sha256"].as_str().ok_or(DRIFT)?)?;
    let candidate = replay(&logs)?;
    // Compare the exact bytes we generated. Parsing decimal sums of two
    // timings a second time can round to an adjacent floating-point value.
    if fs::read(output.join("blind.json"))? != encoded(&anonymous)?
        || fs::read(output.join("scores.json"))? != encoded(&json!(scores))?
        || fs::read(output.join("metrics.json"))? != encoded(&gate::metrics(&scores))?
        || fs::read(output.join("calls-candidate.json"))? != encoded(&json!(candidate))?
    {
        return Err("scoring_artifact_changed".into());
    }
    let baseline = read("calls-baseline.json")?;
    let resolution = output
        .join("adjudicate.json")
        .try_exists()?
        .then(|| read("adjudicate.json"))
        .transpose()?;
    let report = gate::evaluate(
        &scores,
        [&read("judge-1.json")?, &read("judge-2.json")?],
        resolution.as_ref(),
        &candidate,
        baseline.as_array().ok_or(INVALID)?,
    )?;
    save(&output.join("gates.json"), &report)?;
    Ok(
        json!({"checks":report["checks"],"quality":report["quality"],"disagreements":report["disagreements"]}),
    )
}
