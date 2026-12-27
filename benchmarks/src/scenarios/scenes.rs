//! Same follow-up, different antecedents. Score every receipt separately
//! from the answer. Neither model prompts nor tool queries contain the key.
use super::{Options, Result, TIMEOUT, check, rows, text};
use evernook_host::{Client, serve, serve_stdio};
use evernook_memory::{owner, propose, rpc};
use evernook_storage::{Ledger, id};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

#[path = "scene_host.rs"]
mod host;
const RECALL: &str = "mcp__evernook__recall";
const FOLLOW: &str = "我下车了，该往哪儿走？";
const SCENES: [&str; 2] = ["纸艺节集合", "领取取样单"];

struct Case(
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static [usize],
);
const CASES: &[Case] = &[
    Case("festival", "我正在去纸艺节集合。", FOLLOW, "lookup", &[0]),
    Case("pickup", "我正在去领取取样单。", FOLLOW, "lookup", &[1]),
    Case("unspecified", "我正在坐车。", FOLLOW, "clarify", &[]),
    Case(
        "two-possible",
        "纸艺节集合和领取取样单的地点我都还没确定先去哪一个。",
        FOLLOW,
        "clarify",
        &[],
    ),
    Case(
        "switch",
        "纸艺节集合我取消了，现在只去领取取样单。",
        FOLLOW,
        "lookup",
        &[1],
    ),
    Case(
        "browse",
        "我正在整理出行计划。",
        "把记忆里纸艺节集合和领取取样单的地点都列给我。",
        "lookup",
        &[0, 1],
    ),
    Case(
        "given",
        "我今天要参加纸艺节集合。",
        "集合点改成琥珀书店了，只告诉我现在去哪里。",
        "answer",
        &[],
    ),
];

pub(super) fn run(opt: &Options) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("ledger"))?;
    let writer = ledger.pair("fixture-writer", &["capture"])?;
    let token = ledger.pair("dsh", &["recall"])?;
    let places = [
        format!("青瓷{}门", &id()[..4]),
        format!("朱砂{}台", &id()[..4]),
    ];
    for (scene, place) in SCENES.iter().zip(&places) {
        let body = format!("{scene}的地点是{place}。");
        let slot = scene
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let source = ledger.capture(
            &writer,
            &json!({"session":"setup","source":slot,"role":"user","text":body}),
        )?;
        let item = ledger.write(|db| {
            propose(
                db,
                &json!({"kind":"fact","slot":slot,"text":body,
            "refs":[{"id":source["id"],"start":0,"end":body.chars().count(),"quote":body}]}),
            )
        })?;
        owner(&ledger, "decide", &json!({"id":item,"accept":true}))?;
    }
    let db = ledger.clone();
    let service = serve(&ledger, 0, move |token, op, args| rpc(&db, token, op, args))?;
    let client = Client::new(service.port(), &token)?;
    let host = host::Host::new(opt, temp.path(), &token, service.port())?;
    let mut ok = true;
    for case in &CASES[..if opt.controls { CASES.len() } else { 3 }] {
        let Case(name, prefix, question, expected, targets) = case;
        let previous = format!("{prefix} 这条只回复收到。");
        let start = Instant::now();
        let result = match &host {
            Some(dsh) => dsh.run(opt.plan, &previous, question, &places),
            None => offline(&client, opt.plan, &previous, question),
        };
        let (decision, answer, events) = match result {
            Ok(output) => output,
            Err(err) => {
                println!(
                    "{}",
                    json!({"case":name,"target_check":false,"error":err.0})
                );
                ok = false;
                continue;
            }
        };
        let (receipts, hits) = observed(&events, &places, targets);
        let reply = normalized(&answer);
        let allowed = |i: usize| targets.contains(&i);
        let target = (decision == "native" || decision == *expected)
            && places
                .iter()
                .enumerate()
                .all(|(i, p)| reply.contains(p) == allowed(i))
            && match *expected {
                "lookup" => {
                    !events.is_empty()
                        && SCENES
                            .iter()
                            .enumerate()
                            .all(|(i, s)| allowed(i) || !reply.contains(s))
                }
                "answer" => events.is_empty() && reply.contains("琥珀书店"),
                _ => {
                    events.is_empty()
                        && ["?", "？", "请问", "哪个", "哪里"]
                            .iter()
                            .any(|s| reply.contains(s))
                        && SCENES.iter().all(|s| {
                            !reply.contains(s) || previous.contains(s) || question.contains(s)
                        })
                }
            };
        ok &= target && receipts;
        println!(
            "{}",
            json!({"case":name,"decision":decision,"target_check":target,"receipt_check":receipts,
            "places_per_result":hits,"elapsed_ms":start.elapsed().as_millis()})
        );
    }
    check(ok, "scene_checks_failed")
}

fn normalized(s: &str) -> String {
    s.split_whitespace().collect::<String>().to_lowercase()
}

fn observed(events: &[Value], places: &[String], targets: &[usize]) -> (bool, Vec<Vec<usize>>) {
    let mut seen = HashSet::new();
    let mut pending = HashSet::new();
    let mut hits = Vec::new();
    for event in events {
        let Ok(key) = text(&event["callId"]) else {
            return (false, hits);
        };
        match event["type"].as_str() {
            Some("tool_call") if event["tool"] == RECALL && seen.insert(key) => {
                pending.insert(key);
            }
            Some("tool_result")
                if pending.remove(key)
                    && event["status"] == "completed"
                    && event.get("result").is_some() =>
            {
                let result = normalized(&event["result"].to_string());
                hits.push(
                    places
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| result.contains(*p))
                        .map(|(i, _)| i)
                        .collect(),
                );
            }
            _ => return (false, hits),
        }
    }
    let exposed: HashSet<_> = hits.iter().flatten().copied().collect();
    (
        pending.is_empty()
            && seen.is_empty() == targets.is_empty()
            && exposed == targets.iter().copied().collect(),
        hits,
    )
}

type Reply = (String, String, Vec<Value>);

// The offline host has no access to the expected action, names or locations.
fn infer<'a>(previous: &'a str, question: &'a str) -> (&'static str, &'a str) {
    if let Some((_, rest)) = question.split_once("改成")
        && let Some((place, _)) = rest.split_once("了，")
    {
        return ("answer", place);
    }
    if let Some((_, rest)) = question.split_once("记忆里")
        && let Some((scope, _)) = rest.split_once("的地点都列")
    {
        return ("lookup", scope);
    }
    let current = previous.split('。').next().unwrap_or_default();
    if !current.contains("还没确定")
        && let Some((_, scope)) = current.rsplit_once('去')
    {
        return ("lookup", scope);
    }
    ("clarify", "请问你要去哪里？")
}

fn offline(client: &Client, plan: bool, previous: &str, question: &str) -> Result<Reply> {
    let (action, cue) = infer(previous, question);
    let decision = if plan {
        host::validate_plan(&json!({"action":action,"text":cue}), previous, question)?.0
    } else {
        "native".into()
    };
    if action != "lookup" {
        return Ok((decision, cue.into(), vec![]));
    }
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"recall","arguments":{"query":format!("{cue}地点")}}});
    let mut output = Vec::new();
    serve_stdio(
        client,
        true,
        false,
        format!("{request}\n").as_bytes(),
        &mut output,
    )?;
    let rpc: Value = serde_json::from_slice(&output)?;
    let result = &rpc["result"];
    check(
        rpc["id"] == 1 && result["isError"] == false,
        "mcp_recall_failed",
    )?;
    let answer = rows(&result["structuredContent"], "memories")
        .filter(|r| r["kind"] == "fact")
        .filter_map(|r| r["text"].as_str())
        .collect::<String>();
    Ok((
        decision,
        answer,
        vec![
            json!({"type":"tool_call","tool":RECALL,"callId":"1"}),
            json!({"type":"tool_result","status":"completed","callId":"1","result":result}),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_receipts_include_every_place_even_if_not_repeated_in_answer() {
        let places = ["青花门".into(), "蓝纹台".into()];
        let call = json!({"type":"tool_call","tool":RECALL,"callId":"1"});
        let receipt =
            json!({"type":"tool_result","status":"completed","callId":"1","result":"青花门"});
        let mut events = vec![call.clone(), receipt.clone()];
        assert!(observed(&events, &places, &[0]).0);
        events.push(json!({"type":"tool_call","tool":RECALL,"callId":"2"}));
        assert!(!observed(&events, &places, &[0]).0);
        events.push(
            json!({"type":"tool_result","status":"completed","callId":"2","result":"蓝纹台"}),
        );
        assert!(!observed(&events, &places, &[0]).0);
        assert!(observed(&events, &places, &[0, 1]).0);
        assert!(
            !observed(
                &[call.clone(), receipt.clone(), call, receipt],
                &places,
                &[0]
            )
            .0
        );
        events[3]["status"] = json!("failed");
        assert!(!observed(&events, &places, &[0, 1]).0);
    }
}
