//! A separate arm for the actual buffered host. Observe authorized reads
//! at the service boundary. Never supply a question-specific slot or source.
use super::{
    Generate, check_prompt, checked_reply, elapsed,
    fixtures::{self, Probe, probes},
    generator, has_quote, payload, usage, verify_budget,
};
use evernook_host::{Client, run_turn, serve};
use evernook_memory::rpc;
use evernook_models::Models;
use evernook_storage::{Ledger, Result};
use serde_json::{Value, json};
use std::{path::Path, sync::mpsc, time::Instant};

pub fn host_turns(probe: Option<&str>, entry: Option<&Path>) -> Result<Vec<Value>> {
    let generate = generator(entry)?;
    let temp = tempfile::tempdir()?;
    let mut rows = Vec::new();
    for (i, scenario) in probes().iter().enumerate() {
        if probe.is_some_and(|name| name != format!("{}/{}", scenario.scene, scenario.kind)) {
            continue;
        }
        let ledger = Ledger::create(temp.path().join(i.to_string()))?;
        let (_, quote) = fixtures::seed(&ledger, scenario.source)?;
        let mut row = json!({"arm":"host","scene":scenario.scene,"kind":scenario.kind,
            "question":scenario.question,"rubric":scenario.rubric});
        if let Err(e) = turn(
            &ledger,
            scenario,
            quote,
            entry.map(|_| &generate as &Generate),
            &mut row,
        ) {
            row["answer_error"] = json!(e.0);
        }
        rows.push(row);
    }
    if rows.is_empty() {
        return Err("unknown_situated_probe".into());
    }
    Ok(rows)
}

fn turn(
    ledger: &Ledger,
    probe: &Probe,
    quote: &str,
    generate: Option<&Generate>,
    row: &mut Value,
) -> Result<()> {
    let models = Models::new(ledger, None)?;
    let store = ledger.clone();
    let (send, receive) = mpsc::channel();
    let server = serve(ledger, 0, move |token, op, args| {
        let reply = match op {
            "capture" | "capture.receipt" | "evidence" => store.rpc(token, op, args),
            "session.end" => models.end_session(token, args),
            "context" => models.context(token, args),
            "read_fact" => rpc(&store, token, op, args),
            _ => Err("unknown_operation".into()),
        }?;
        if matches!(op, "context" | "read_fact") {
            send.send((op.to_owned(), args.clone(), reply.clone()))
                .map_err(|_| "invalid_probe_control")?;
        }
        Ok(reply)
    })?;
    let client = Client::new(
        server.port(),
        &ledger.pair("situated-host", &["capture", "recall"])?,
    )?;
    let start = Instant::now();
    let result = run_turn(
        &client,
        "fresh",
        "1",
        probe.question,
        |prompt| {
            row["host_before_generation_ms"] = json!(elapsed(start));
            let reads = receive.try_iter().collect::<Vec<_>>();
            row["context_reads"] = json!(reads.iter().filter(|r| r.0 == "context").count());
            row["previous_reads"] = json!(reads.iter().filter(|r| r.0 == "read_fact").count());
            let Some(((name, query, context), rest)) = reads.split_first() else {
                return Err("missing_probe_recall".into());
            };
            if name != "context"
                || query["query"] != probe.question
                || query["egress"] != true
                || rest.len() > 1
            {
                return Err("invalid_probe_control".into());
            }
            row["context_bytes"] = json!(verify_budget(context)?);
            if let [(op, request, reply)] = rest {
                if op != "read_fact"
                    || request["previous"] != true
                    || request["previous_for"] != probe.question
                    || request["exclude_evidence"] != query["exclude_evidence"]
                    || request["egress"] != true
                    || !context["memories"].as_array().is_some_and(|rows| {
                        rows.iter().any(|r| {
                            r["fact_key"] == request["slot"] && r["check_previous"] == true
                        })
                    })
                {
                    return Err("unexpected_probe_read".into());
                }
                row["version_bytes"] = json!(verify_budget(reply)?);
                row["requested_quotes"] = request["include_quotes"].clone();
            }
            check_prompt(prompt)?;
            let mut input = payload(prompt)?;
            if input["current_question"] != probe.question {
                return Err("unexpected_probe_question".into());
            }
            let memory = input["memory"].take();
            if probe.scene == "venue"
                && (context.to_string().contains("东门")
                    || (probe.kind != "history" && memory.to_string().contains("东门")))
            {
                return Err("superseded_venue_in_current_prompt".into());
            }
            row["exact_original"] = json!(has_quote(&memory, quote));
            row["prompt_bytes"] = json!(prompt.len());
            row["memory"] = memory;
            let Some(generate) = generate else {
                return Ok("合成占位答复。".into());
            };
            let began = Instant::now();
            let answer = checked_reply(generate, prompt);
            row["generation_ms"] = json!(elapsed(began));
            let answer = answer?;
            row["answer_usage"] = usage(&answer);
            Ok(answer.text)
        },
        true,
        None,
    )?;
    if result["replayed"] != false || receive.try_recv().is_ok() {
        return Err("invalid_probe_control".into());
    }
    if generate.is_some() {
        row["answer"] = result["text"].clone()
    }
    Ok(())
}
