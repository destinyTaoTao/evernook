use super::{Options, TIMEOUT, check, fixture::Fixture, rows, text};
use evernook_host::{Client, run_headless, run_turn, serve};
use evernook_memory::{owner, rpc};
use evernook_models::Models;
use evernook_storage::{Ledger, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) fn run(name: &str, opt: &Options) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("ledger"))?;
    let config = ledger.root.join("models.json");
    let _provider = Fixture::configure(&config, opt.live, name == "long")?;
    let sessions = Models::new(&ledger, None)?;
    let db = ledger.clone();
    let service = serve(&ledger, 0, move |token, op, args| match op {
        "capture" | "capture.receipt" | "evidence" => db.rpc(token, op, args),
        "session.end" => sessions.end_session(token, args),
        _ => rpc(&db, token, op, args),
    })?;
    let client =
        |entry: &str, scopes: &[&str]| Client::new(service.port(), &ledger.pair(entry, scopes)?);
    let book = Book {
        ledger: &ledger,
        config: &config,
        entry: opt.entry.as_deref(),
        writer: client("fixture-writer", &["capture"])?,
        reader: client("fixture-dsh", &["capture", "recall"])?,
        review: client("fixture-review", &["confirm"])?,
    };
    match name {
        "long" => book.long(),
        "persona" => book.persona(),
        "negation" => book.negation(),
        "correction" => book.revision("correct"),
        "change" => book.revision("change"),
        _ => Err("invalid_suite".into()),
    }
}

struct Book<'a> {
    ledger: &'a Ledger,
    config: &'a Path,
    entry: Option<&'a Path>,
    writer: Client,
    reader: Client,
    review: Client,
}

fn days_ago(days: u64) -> Result<u64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "clock_error")?;
    Ok(now.as_millis() as u64 - days * 86_400_000)
}

fn contains(packet: &Value, layer: &str, word: &str) -> bool {
    rows(packet, layer).any(|r| r["text"].as_str().is_some_and(|s| s.contains(word)))
}

impl Book<'_> {
    // A new worker on each invocation must resume using durable job progress.
    fn work(&self, daily: bool, status: &str) -> Result<Value> {
        let models = Models::new(&Ledger::open(&self.ledger.root)?, Some(self.config))?;
        let state = models.command("run-jobs", &json!({"daily":daily}))?;
        check(state["status"] == status, "unexpected_job_state")?;
        let recent = models.command("status", &json!({}))?["recent"][0].clone();
        if status != "idle" {
            check(
                recent["kind"] == if daily { "dream" } else { "micro" },
                "unexpected_job_kind",
            )?;
            println!(
                "{}",
                json!({"status":status,"job":recent["kind"],"accepted":recent["accepted"],
                "rejected":recent["rejected"]})
            );
        }
        Ok(recent)
    }

    fn record(&self, session: &str, lines: &[&str], day: Option<u64>) -> Result<()> {
        for (i, line) in lines.iter().enumerate() {
            self.writer.call(
                "capture",
                &json!({"session":session,"source":i.to_string(),"role":"user",
                "text":line,"occurred_at":day.map(|d|d+60_000*i as u64)}),
            )?;
        }
        self.writer
            .call("session.end", &json!({"session":session}))?;
        self.work(false, "completed")?;
        Ok(())
    }

    fn view(&self, key: &str) -> Result<String> {
        let views = owner(self.ledger, "export", &json!({}))?;
        Ok(fs::read_to_string(text(&views[key])?)?)
    }

    fn ask(&self, turn: &str, question: &str) -> Result<(String, Value)> {
        let mut injected = Value::Null;
        let reply = run_turn(
            &self.reader,
            "questions",
            turn,
            question,
            |prompt| {
                let packet: Value =
                    serde_json::from_str(prompt.split_once('\n').ok_or("invalid_prompt")?.1)?;
                injected = packet["memory"].clone();
                if let Some(entry) = self.entry {
                    return Ok(run_headless(entry, prompt, TIMEOUT)?.text);
                }
                // A small extractive stand-in consumes only the actual compact prompt.
                let query = text(&packet["current_question"])?;
                if query.contains("只列当前") {
                    return Ok(["memories", "active", "care"]
                        .into_iter()
                        .flat_map(|k| rows(&injected, k))
                        .filter_map(|r| r["text"].as_str())
                        .collect::<String>());
                }
                let needle = query
                    .split_once("关于")
                    .and_then(|(_, q)| q.split('，').next())
                    .ok_or("missing_query")?;
                rows(&injected, "evidence")
                    .filter(|r| r["role"] == "user")
                    .filter_map(|r| r["text"].as_str())
                    .find(|s| s.contains(needle))
                    .map(String::from)
                    .ok_or_else(|| "original_missing_in_prompt".into())
            },
            true,
            None,
        )?;
        let saved = self
            .reader
            .call("evidence", &json!({"evidence":reply["assistant_id"]}))?;
        check(
            reply["replayed"] == false
                && saved["text"] == reply["text"]
                && saved["role"] == "assistant",
            "reply_not_saved",
        )?;
        Ok((text(&reply["text"])?.into(), injected))
    }

    fn long(&self) -> Result<()> {
        let anchors = [
            (0, "青瓷样盒", "青瓷样盒的编号是 QC-47B，标签朝左。"),
            (30, "松针色票", "松针色票的封签是 SN-82K，留白两格。"),
            (59, "琥珀挂签", "琥珀挂签的批号是 HP-39M，背面有圆点。"),
        ];
        let mut ids = Vec::new();
        let start = days_ago(1)?;
        for i in 0..60usize {
            let filler = format!("打样检查第{}步，纸张边缘平整。", i + 1);
            let anchor = anchors.iter().find(|a| a.0 == i);
            let role = if anchor.is_some() || i % 2 == 0 {
                "user"
            } else {
                "assistant"
            };
            let line = anchor.map_or(filler.as_str(), |a| a.2);
            let receipt = self.writer.call(
                "capture",
                &json!({"session":"proofs","source":i.to_string(),
                "role":role,"text":line,"occurred_at":start+i as u64*1000}),
            )?;
            ids.push(text(&receipt["id"])?.to_string());
        }
        check(
            ids.iter().collect::<HashSet<_>>().len() == 60,
            "duplicate_id",
        )?;
        self.writer
            .call("session.end", &json!({"session":"proofs"}))?;
        for (end, state) in [
            (24, "partial"),
            (48, "partial"),
            (60, "completed"),
            (60, "idle"),
        ] {
            let recent = self.work(false, state)?;
            let done = self.ledger.read(|db| {
                Ok(db
                    .prepare("SELECT evidence FROM micro_processed")?
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<std::result::Result<HashSet<_>, _>>()?)
            })?;
            check(
                done.len() == end && ids[..end].iter().all(|id| done.contains(id)),
                "wrong_micro_prefix",
            )?;
            check(
                state == "idle" || recent["accepted"].as_u64().unwrap_or(0) > 0,
                "empty_micro_page",
            )?;
            println!("{}", json!({"state":state,"processed":end}));
        }
        for (index, label, original) in anchors {
            let query = format!("关于{label}，请逐字给出我当时写下的整句原话，保留编号和标点。");
            let raw = self.reader.call(
                "context",
                &json!({"query":query,"budget":8192,"egress":true}),
            )?;
            check(
                rows(&raw, "evidence").any(|r| r["id"] == ids[index] && r["text"] == original),
                "original_not_recalled",
            )?;
            let (answer, injected) = self.ask(&index.to_string(), &query)?;
            check(
                rows(&injected, "evidence").any(|r| r["role"] == "user" && r["text"] == original),
                "original_not_injected",
            )?;
            check(answer.contains(original), "verbatim_answer_mismatch")?;
            println!("{}", json!({"anchor":index+1,"verified":label}));
        }
        Ok(())
    }

    fn negation(&self) -> Result<()> {
        self.record("shopping", &["这周不用提醒我买纸盒。"], None)?;
        self.work(true, "completed")?;
        let raw = self
            .reader
            .call("context", &json!({"query":"买纸盒","deep":true}))?;
        check(
            !self.view("ACTIVE")?.contains("纸盒"),
            "negation_in_active_view",
        )?;
        let (answer, injected) =
            self.ask("one", "这周关于买纸盒，我对提醒的要求是什么？请简短回答。")?;
        for packet in [raw, injected] {
            check(
                contains(&packet, "evidence", "不用提醒")
                    && ["active", "care"]
                        .iter()
                        .all(|k| rows(&packet, k).next().is_none()),
                "negation_promoted_or_lost",
            )?;
        }
        check(
            answer.contains("纸盒")
                && Regex::new("(不用|不需要|无需|不要|不必|不会|不)再?提醒")
                    .unwrap()
                    .is_match(&answer),
            "negation_answer",
        )
    }

    fn approve_place(&self, marker: &str) -> Result<Value> {
        let pending = self.review.call("proposal.list", &json!({}))?;
        let mut matches = pending
            .as_array()
            .ok_or("invalid_proposals")?
            .iter()
            .filter(|p| {
                p["kind"] == "fact" && p["text"].as_str().is_some_and(|s| s.contains(marker))
            });
        let item = matches.next().ok_or("place_proposal_missing")?;
        check(matches.next().is_none(), "ambiguous_place_proposal")?;
        owner(
            self.ledger,
            "decide",
            &json!({"id":item["id"],"accept":true}),
        )?;
        Ok(item.clone())
    }

    fn revision(&self, action: &str) -> Result<()> {
        self.record("place", &["周末活动的集合地点是东门。"], None)?;
        let original = self.approve_place("东门")?;
        self.record(
            "plans",
            &["明天提醒我到东门集合。", "明天提醒我买票。"],
            None,
        )?;
        let before = self.reader.call("context", &json!({"query":"周末活动"}))?;
        let initial = self.view("ACTIVE")?;
        check(
            ["东门", "买票"]
                .iter()
                .all(|w| initial.contains(w) && contains(&before, "active", w)),
            "incomplete_initial_plans",
        )?;
        let line = if action == "correct" {
            "更正：周末活动的集合地点我之前说错了，从一开始就在西门。"
        } else {
            "活动安排刚刚变了，周末活动从现在起改到西门集合。"
        };
        self.record("revision", &[line], None)?;
        let new = self.approve_place("西门")?;
        let current = self
            .reader
            .call("fact", &json!({"slot":original["slot"]}))?;
        check(
            new["action"] == action
                && new["slot"] == original["slot"]
                && current["id"] == new["id"],
            "incorrect_revision",
        )?;
        self.work(true, "completed")?;
        let raw = self
            .reader
            .call("context", &json!({"query":"周末活动的集合地点和提醒"}))?;
        let active = self.view("ACTIVE")?;
        check(
            !active.contains("东门") && active.contains("买票"),
            "incorrect_active_view",
        )?;
        let (answer, injected) = self.ask(
            "one",
            "周末活动现在在哪里集合？还有什么需要提醒我？请只列当前有效的地点和事项。",
        )?;
        for packet in [&raw, &injected] {
            check(
                ["active", "care"]
                    .iter()
                    .all(|k| !contains(packet, k, "东门")),
                "stale_reminder",
            )?;
        }
        check(
            (contains(&raw, "active", "买票") || contains(&raw, "care", "买票"))
                && contains(&injected, "active", "买票")
                && contains(&injected, "memories", "西门"),
            "current_plans_lost",
        )?;
        check(
            answer.contains("西门") && answer.contains("买票") && !answer.contains("东门"),
            "revision_answer",
        )
    }

    fn persona(&self) -> Result<()> {
        let conversations = [
            [
                "这是合成演练，我在制作纸盒记录器。",
                "我喜欢详细的回答。",
                "纸样放在蓝色笔记本旁。",
                "周末先核对三张插图。",
                "把原型预算设为七十元。",
                "绿色指示灯还要检查。",
                "校验流程是先复制纸样，再核对版本号。",
                "如果纸样错页，先比较页码。",
                "今天还没核对三张插图。",
                "我偏好使用Python。",
            ],
            [
                "今天开始我更喜欢简洁的回答。",
                "七十元是我说错了，预算从起初就是七十七元。",
                "三张插图都已核对。",
                "绿色指示灯还没检查，下次可以问我进度。",
                "先比较页码成功找到了错页。",
                "作为我的助理请始终用温和直接的口吻，先写结论。",
                "蓝色笔记本现在在测试桌右边。",
                "我计划明天检查绿色指示灯。",
                "第二次测试也靠页码和版本号找到了错页。",
                "我偏好列表格式。",
            ],
        ];
        let recall = self.ledger.pair("synthetic-maneki", &["recall"])?;
        for (i, lines) in conversations.iter().enumerate() {
            self.record(
                &format!("session-{i}"),
                lines,
                Some(days_ago(2 - i as u64)?),
            )?;
        }
        self.work(true, "completed")?;
        let pending = self.review.call("proposal.list", &json!({}))?;
        let persona = pending
            .as_array()
            .ok_or("invalid_proposals")?
            .iter()
            .find(|p| {
                p["kind"] == "soul"
                    && p["text"]
                        .as_str()
                        .is_some_and(|s| s.contains("温和") || s.contains("结论"))
            })
            .ok_or("missing_persona_proposal")?;
        let line = text(&persona["text"])?;
        let before = rpc(self.ledger, &recall, "context", &json!({"query":""}))?;
        check(
            before["soul"] == json!([]) && !self.view("SOUL")?.contains(line),
            "persona_visible_before_approval",
        )?;
        let receipt = self.writer.call(
            "capture",
            &json!({"session":"synthetic-review","source":"accept",
            "role":"user","text":"同意这个合成提案。","proposal":persona["id"],"approve":true}),
        )?;
        self.review.call(
            "proposal.decide",
            &json!({"memory_id":persona["id"],"approval_id":receipt["id"]}),
        )?;
        check(
            self.view("SOUL")?.contains(line),
            "persona_missing_from_view",
        )?;
        let reopened = Ledger::open(&self.ledger.root)?;
        let db = reopened.clone();
        let server = serve(&reopened, 0, move |token, op, args| {
            rpc(&db, token, op, args)
        })?;
        let after = Client::new(server.port(), &recall)?.call(
            "context",
            &json!({"query":"早安，蓝色笔记本在哪？","deep":true}),
        )?;
        check(
            rows(&after, "soul").any(|r| r["id"] == persona["id"])
                && contains(&after, "evidence", "蓝色笔记本"),
            "missing_cross_host_persona",
        )?;
        println!(
            "{}",
            json!({"messages":20,"persona":rows(&after,"soul").count(),"care":rows(&after,"care").count()})
        );
        Ok(())
    }
}
