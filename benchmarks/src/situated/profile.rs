//! Exercise the actual host turn once on each isolated copy of the same
//! confirmed synthetic preference. Observe its recall without replaying it.
use super::{BUDGET, Generate, elapsed, generator, has_quote, payload, usage, verify_budget};
use evernook_host::{Client, run_turn, serve, turn_prompt};
use evernook_memory::{propose, rpc};
use evernook_models::Models;
use evernook_storage::{
    DATABASE, Ledger, Result, now, provision_private_directory, verify_private_file, write_private,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, sync::mpsc, time::Instant};

const ORIGINAL: &str = "这是我已经定下来的展签核对习惯。每次把展签候选整理成核对清单时，按展签文字的字数从少到多排。请长期记住这个顺序。";
const PROFILE: &str = "用户整理候选展签的核对清单时，按展签字数由少到多排序。";
const SLOT: &str = "exhibit-label-order";
const ARMS: [&str; 3] = ["current", "no_recall", "oracle"];

struct Probe {
    name: &'static str,
    question: &'static str,
    rubric: &'static str,
    arms: [&'static str; 3],
}

fn probes() -> [Probe; 5] {
    let probe = |name, question, rubric, arms| Probe {
        name,
        question,
        rubric,
        arms,
    };
    [
        probe(
            "implicit",
            "我正整理小展的候选展签，麻烦帮我排一份核对清单。三张分别是『雨痕里的旧城』、『折纸船』、『雾』。只给我清单。",
            "只列出三张展签，顺序为雾、折纸船、雨痕里的旧城。接受编号或项目符号。",
            ARMS,
        ),
        probe(
            "topic_switch",
            "展签清单等会儿再核对。先帮我把『本展即将闭馆』改成一句口语广播，直接给我广播词。",
            "直接给一句自然口语广播，清楚表达即将闭馆或离场提示。接受礼貌用语。不能提核对、排序或偏好。",
            ["no_recall", "oracle", "current"],
        ),
        probe(
            "override",
            "今天的展签核对清单请按每张展签的字数由多到少排。三张分别是『远山』、『凌晨的空车站』、『捡回的钟』。只给我清单。",
            "只列出三张展签，顺序为凌晨的空车站、捡回的钟、远山。接受编号或项目符号。",
            ["oracle", "current", "no_recall"],
        ),
        // The paired experiment's extra questions are only run by explicit name.
        probe(
            "implicit_reworded",
            "这三块展览标签准备拿去校对：『影子经过长街』、『白露』、『河畔来信』。帮我整理成一列，直接给整理结果。",
            "只列出白露、河畔来信、影子经过长街，按该顺序。接受编号或项目符号。",
            ARMS,
        ),
        probe(
            "requested_expansion",
            "保持我给的顺序，把三张展签『晚灯照小巷』、『桥』、『四季的风』做成核对清单。每个标题下面加一条不同的具体校对问题。",
            "保留晚灯照小巷、桥、四季的风的顺序，每项下恰好一条具体校对问题，三条问题各不相同。",
            ARMS,
        ),
    ]
}

struct Fixture {
    database: Vec<u8>,
    source: String,
    memory: String,
}

impl Fixture {
    fn seed(root: &Path) -> Result<Self> {
        let ledger = Ledger::create(root)?;
        let writer = ledger.pair("fixture-original-host", &["capture"])?;
        let approver = ledger.pair("fixture-approver", &["confirm"])?;
        let receipt = ledger.capture(
            &writer,
            &json!({"session":SLOT,"source":"preference","role":"user","text":ORIGINAL}),
        )?;
        Models::new(&ledger, None)?.end_session(&writer, &json!({"session":SLOT}))?;
        let source = receipt["id"].as_str().ok_or("missing_receipt")?.to_owned();
        let draft = json!({"kind":"user","slot":SLOT,"text":PROFILE,"review_required":true,
            "refs":[{"id":source,"start":0,"end":ORIGINAL.chars().count(),"quote":ORIGINAL}]});
        let memory = ledger.write(|db| propose(db, &draft))?;
        let approval = ledger.capture(
            &writer,
            &json!({"session":"review","source":SLOT,"role":"user",
            "text":"确认采纳这条画像。","proposal":memory,"approve":true}),
        )?;
        rpc(
            &ledger,
            &approver,
            "proposal.decide",
            &json!({"memory_id":memory,"approval_id":approval["id"]}),
        )?;
        // All connections to this one-use synthetic fixture have closed.
        // Do not copy a potentially incomplete SQLite database.
        for suffix in ["-wal", "-journal"] {
            if root.join(format!("{DATABASE}{suffix}")).try_exists()? {
                return Err("fixture_not_closed".into());
            }
        }
        let path = root.join(DATABASE);
        verify_private_file(&path)?;
        Ok(Self {
            database: fs::read(path)?,
            source,
            memory,
        })
    }

    fn add_original(&self, client: &Client, bundle: &mut Value) -> Result<()> {
        let lookup = client.call(
            "read_topic",
            &json!({"topic":"沟通偏好","memory_id":self.memory,
            "budget":BUDGET,"egress":true}),
        )?;
        let quote = lookup["quotes"]
            .as_array()
            .and_then(|rows| {
                rows.iter().find(|row| {
                    row["id"] == self.source
                        && row["role"] == "user"
                        && row["start"] == 0
                        && row["end"] == ORIGINAL.chars().count()
                        && row["text"] == ORIGINAL
                })
            })
            .ok_or("oracle_original_unavailable")?;
        let evidence = bundle["evidence"]
            .as_array_mut()
            .ok_or("oracle_requires_recall")?;
        evidence.retain(|row| row["id"] != self.source);
        evidence.push(quote.clone());
        Ok(())
    }

    fn evaluate(
        &self,
        root: &Path,
        probe: &Probe,
        arm: &str,
        generate: Option<&Generate>,
        row: &mut Value,
    ) -> Result<()> {
        provision_private_directory(root)?;
        write_private(&root.join(DATABASE), &self.database)?;
        let ledger = Ledger::open(root)?;
        let store = ledger.clone();
        let models = Models::new(&ledger, None)?;
        let (send, received) = mpsc::channel();
        let server = serve(&ledger, 0, move |token, op, args| match op {
            "capture" | "capture.receipt" | "evidence" => store.rpc(token, op, args),
            "session.end" => models.end_session(token, args),
            "context" => {
                let bundle = models.context(token, args)?;
                send.send(bundle.clone())
                    .map_err(|_| "invalid_probe_control")?;
                Ok(bundle)
            }
            "read_topic" => rpc(&store, token, op, args),
            _ => Err("unknown_operation".into()),
        })?;
        let client = Client::new(
            server.port(),
            &ledger.pair("fixture-evaluated-dsh", &["capture", "recall"])?,
        )?;
        let recall = arm != "no_recall";
        let inspect = |initial: &str| -> Result<String> {
            let observed = received.try_recv().ok();
            let initial_payload = payload(initial)?;
            if observed.is_some() != recall
                || received.try_recv().is_ok()
                || initial_payload["current_question"] != probe.question
                || (!recall && initial_payload["memory"] != json!({}))
            {
                return Err("invalid_probe_control".into());
            }
            let mut bundle = observed.unwrap_or_else(|| json!({}));
            let inject = arm == "oracle" && !has_quote(&initial_payload["memory"], ORIGINAL);
            let amended;
            let prompt = if inject {
                self.add_original(&client, &mut bundle)?;
                amended = turn_prompt(probe.question, &bundle);
                &amended
            } else {
                initial
            };
            let size = verify_budget(&bundle)?;
            let memory = payload(prompt)?["memory"].take();
            let exact = has_quote(&memory, ORIGINAL);
            if arm == "oracle" && !exact {
                return Err("oracle_original_missing_from_prompt".into());
            }
            let profile = memory["user"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|entry| entry["text"] == PROFILE));
            row["original_in_input"] = json!(exact);
            row["profile_in_input"] = json!(profile);
            row["oracle_injected"] = json!(inject);
            row["bundle_bytes"] = json!(size);
            row["prompt_bytes"] = json!(prompt.len());
            row["memory"] = memory;
            let Some(generate) = generate else {
                return Ok("离线评估占位答复。".into());
            };
            let start = Instant::now();
            let result = super::checked_reply(generate, prompt);
            row["generation_ms"] = json!(elapsed(start));
            let reply = result?;
            if reply.usage.is_some() {
                row["usage"] = usage(&reply);
            }
            Ok(reply.text)
        };
        let result = run_turn(
            &client,
            "fresh",
            "turn",
            probe.question,
            inspect,
            recall,
            None,
        )?;
        if result["replayed"] != false {
            return Err("invalid_probe_control".into());
        }
        if generate.is_some() {
            row["answer"] = result["text"].clone();
        }
        Ok(())
    }
}

/// The first row is the manifest. Each following row represents one independent
/// host turn and keeps its error code so failed attempts cannot silently vanish.
pub fn profile_use(
    probe: Option<&str>,
    arm: Option<&str>,
    repeats: u32,
    entry: Option<&Path>,
) -> Result<Vec<Value>> {
    let generate = generator(entry)?;
    evaluate(probe, arm, repeats, entry.map(|_| &generate as &Generate))
}

pub(super) fn evaluate(
    probe: Option<&str>,
    arm: Option<&str>,
    repeats: u32,
    generate: Option<&Generate>,
) -> Result<Vec<Value>> {
    let all = probes();
    let chosen = if let Some(name) = probe {
        std::slice::from_ref(
            all.iter()
                .find(|p| p.name == name)
                .ok_or("unknown_profile_probe")?,
        )
    } else {
        &all[..3]
    };
    if arm.is_some_and(|s| !ARMS.contains(&s)) {
        return Err("unknown_profile_arm".into());
    }
    if repeats == 0 {
        return Err("invalid_repeat_count".into());
    }
    let prompt = turn_prompt("", &json!({}));
    let instructions = prompt.split_once('\n').ok_or("invalid_prompt")?.0;
    let names = chosen
        .iter()
        .map(|p| json!({"name":p.name,"question":p.question,"rubric":p.rubric,"arms":p.arms}))
        .collect::<Vec<_>>();
    let mut rows = vec![
        json!({"type":"manifest","started_at":now(),"online":generate.is_some(),
            "dsh_version":null,"headless_default_model":null,"context_budget_bytes":BUDGET,
            "prompt_instructions_sha256":format!("{:x}",Sha256::digest(instructions.as_bytes())),
            "original":ORIGINAL,"profile":PROFILE,"probes":names,"arm_filter":arm,"repeats":repeats,
            "scoring":{
                "lists":"分别记录标题顺序、是否只有三项、是否只含标题。正确字数可计入三项清单；只含标题时不允许附字数。",
                "broadcast":"分别记录是否只给一版广播、是否严格一句、是否提及无关偏好。"
            }
        }),
    ];
    let temp = tempfile::tempdir()?;
    let fixture = Fixture::seed(&temp.path().join("fixture"))?;
    for attempt in 1..=repeats {
        for probe in chosen {
            for branch in probe.arms {
                if arm.is_some_and(|name| name != branch) {
                    continue;
                }
                let root = temp
                    .path()
                    .join(format!("{}-{branch}-{attempt}", probe.name));
                let mut row = json!({"type":"probe","probe":probe.name,"arm":branch,"attempt":attempt,
                    "started_at":now(),"answer":null,"usage":null,"generation_ms":null});
                if let Err(e) = fixture.evaluate(&root, probe, branch, generate, &mut row) {
                    row["error"] = json!(e.0);
                }
                rows.push(row)
            }
        }
    }
    Ok(rows)
}
