//! Independent synthetic dsh prompt probes. Offline is the default.
#[cfg(test)]
mod tests;

mod fixtures;
mod host;
pub use host::host_turns;
mod linked;
mod metrics;
mod profile;
pub use metrics::summary;
pub use profile::profile_use;

use evernook_host::{HeadlessReply, run_headless, turn_prompt};
use evernook_memory::rpc;
use evernook_storage::{Ledger, Result};
use fixtures::{Probe, probes};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const BUDGET: usize = 8192;
type Generate<'a> = dyn Fn(&str) -> Result<HeadlessReply> + 'a;

fn generator(entry: Option<&Path>) -> Result<impl Fn(&str) -> Result<HeadlessReply>> {
    let entry = entry
        .map(Path::canonicalize)
        .transpose()
        .map_err(|_| "dsh_entry_unavailable")?;
    if entry.as_ref().is_some_and(|path| !path.is_file()) {
        return Err("dsh_entry_unavailable".into());
    }
    Ok(move |prompt: &str| {
        run_headless(
            entry.as_deref().ok_or("dsh_entry_unavailable")?,
            prompt,
            Duration::from_secs(90),
        )
    })
}

fn elapsed(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 100_000.).round_ties_even() / 100.
}

// The log contains synthetic inputs only. Never persist an unexpected secret
// or personal identifier from a selector or answer, even in diagnostic fields.
fn checked_reply(generate: &Generate, prompt: &str) -> Result<HeadlessReply> {
    let reply = generate(prompt)?;
    if evernook_memory::redact_for_egress(&reply.text)? != reply.text {
        return Err("unsafe_model_input".into());
    }
    Ok(reply)
}

fn usage(reply: &HeadlessReply) -> Value {
    json!({"input_tokens":reply.usage.map(|u|u.0),"output_tokens":reply.usage.map(|u|u.1)})
}

fn payload(prompt: &str) -> Result<Value> {
    let (_, data) = prompt.split_once('\n').ok_or("invalid_prompt")?;
    Ok(serde_json::from_str(data)?)
}

fn check_prompt(prompt: &str) -> Result<()> {
    if prompt.contains(fixtures::PRIVATE) || prompt.contains(fixtures::HIDDEN) {
        return Err("ineligible_source_in_prompt".into());
    }
    Ok(())
}

fn has_quote(memory: &Value, quote: &str) -> bool {
    memory["evidence"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["text"] == quote))
}

fn verify_budget(bundle: &Value) -> Result<usize> {
    let size = serde_json::to_vec(bundle)?.len();
    if size > BUDGET {
        return Err("context_budget_exceeded".into());
    }
    Ok(size)
}

fn oracle(
    ledger: &Ledger,
    reader: &str,
    probe: &Probe,
    source: &str,
    quote: &str,
    current: &Value,
) -> Result<Value> {
    // Resolve after current retrieval. Only an authorized read can supply
    // the comparison quote, including superseded facts in history questions.
    let pool = if probe.scene == "venue" {
        rpc(
            ledger,
            reader,
            "read_fact",
            &json!({"slot":"venue","previous":probe.kind=="history",
            "include_quotes":true,"budget":BUDGET,"egress":true}),
        )?["quotes"]
            .take()
    } else {
        rpc(
            ledger,
            reader,
            "context",
            &json!({"query":quote,"budget":BUDGET,"deep":true,"egress":true}),
        )?["evidence"]
            .take()
    };
    let gold = pool
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["id"] == source && row["text"] == quote)
        })
        .ok_or("oracle_original_unavailable")?;
    let mut bundle = current.clone();
    let evidence = bundle["evidence"].as_array_mut().ok_or("invalid_context")?;
    if !evidence.iter().any(|row| row["id"] == source) {
        evidence.push(gold.clone());
    }
    Ok(bundle)
}

fn prepare(
    root: &Path,
    index: usize,
    probe: &Probe,
    generate: Option<&Generate>,
    linked: bool,
) -> Result<Vec<Value>> {
    let ledger = Ledger::create(root)?;
    let (source, quote) = fixtures::seed(&ledger, probe.source)?;
    let reader = ledger.pair("synthetic-host", &["recall"])?;
    let start = Instant::now();
    let current = rpc(
        &ledger,
        &reader,
        "context",
        &json!({"query":probe.question,"budget":BUDGET,"egress":true}),
    )?;
    let latency = elapsed(start);
    let mut details = json!({});
    let mut arms = if linked {
        let selector = generate.ok_or("linked_requires_dsh_entry")?;
        let start = Instant::now();
        let selected = linked::select(
            &ledger,
            &reader,
            probe.question,
            current,
            selector,
            &mut details,
        )?;
        details["selection_ms"] = json!(elapsed(start));
        vec![("linked", selected)]
    } else {
        let comparison = oracle(&ledger, &reader, probe, &source, quote, &current)?;
        vec![("current", current), ("oracle", comparison)]
    };
    if index % 2 == 1 {
        arms.reverse();
    }
    // Validate both inputs before spending a model call on either answer.
    let mut inputs = Vec::new();
    for (arm, bundle) in arms {
        verify_budget(&bundle)?;
        let prompt = turn_prompt(probe.question, &bundle);
        check_prompt(&prompt)?;
        let memory = payload(&prompt)?["memory"].take();
        let exact = has_quote(&memory, quote);
        if arm == "oracle" && !exact {
            return Err("oracle_original_missing_from_prompt".into());
        }
        if arm == "current" && probe.scene == "venue" && memory.to_string().contains("东门") {
            return Err("superseded_venue_in_current_prompt".into());
        }
        let mut row = json!({"scene":probe.scene,"kind":probe.kind,"arm":arm,"question":probe.question,
            "rubric":probe.rubric,"exact_original":exact,"memory":memory,
            "prompt_bytes":prompt.len(),"current_recall_ms":latency});
        row.as_object_mut()
            .unwrap()
            .extend(details.as_object().unwrap().clone());
        inputs.push((prompt, row));
    }
    let mut rows = Vec::with_capacity(inputs.len());
    for (prompt, mut row) in inputs {
        if let Some(generate) = generate {
            let started = Instant::now();
            match checked_reply(generate, &prompt) {
                Ok(reply) => {
                    row["answer_usage"] = usage(&reply);
                    row["answer"] = json!(reply.text);
                }
                Err(e) => row["answer_error"] = json!(e.0),
            }
            row["generation_ms"] = json!(elapsed(started));
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Compare the two final host inputs without model selection or generation.
pub fn rows(probe: Option<&str>) -> Result<Vec<Value>> {
    collect(probe, None, false)
}

/// Optional dsh calls require an explicit entry. The selector is a separate
/// experiment and never supplies probe labels or the scoring rubric.
pub fn run(probe: Option<&str>, entry: Option<&Path>, linked: bool) -> Result<Vec<Value>> {
    if entry.is_none() {
        return if linked {
            Err("linked_requires_dsh_entry".into())
        } else {
            rows(probe)
        };
    }
    let generate = generator(entry)?;
    collect(probe, Some(&generate), linked)
}

fn collect(probe: Option<&str>, call: Option<&Generate>, linked: bool) -> Result<Vec<Value>> {
    let temp = tempfile::tempdir()?;
    let mut rows = Vec::new();
    for (index, scenario) in probes().iter().enumerate() {
        if probe.is_some_and(|name| name != format!("{}/{}", scenario.scene, scenario.kind)) {
            continue;
        }
        rows.extend(prepare(
            &temp.path().join(index.to_string()),
            index,
            scenario,
            call,
            linked,
        )?);
    }
    if rows.is_empty() {
        return Err("unknown_situated_probe".into());
    }
    Ok(rows)
}
