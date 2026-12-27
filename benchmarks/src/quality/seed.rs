//! Replay the original capture, proposal and approval paths on an empty
//! synthetic ledger. The benchmark needs no model provider or host token.
use super::cases::{HISTORY_SLOT, LATER, ORIGINALS, PAST, PREFERENCES, VERSIONS, cases};
use evernook_memory::{owner, propose, rpc};
use evernook_models::Models;
use evernook_storage::{Ledger, Result, fingerprint, timestamp};
use serde_json::{Value, json};

const BEFORE_EXPIRY: &str = "2026-12-11T00:00:00Z";
const EXPIRES: &str = "2026-12-12T00:00:00Z";
const FUTURE: &str = "2097-01-01T00:00:00Z";

fn submit(ledger: &Ledger, mut draft: Value, source: &Value, original: &str) -> Result<String> {
    draft["refs"] =
        json!([{"id":source,"start":0,"end":original.chars().count(),"quote":original}]);
    ledger.write(|db| propose(db, &draft))
}

fn controls(ledger: &Ledger, models: &Models) -> Result<()> {
    let writer = ledger.pair("source", &["capture"])?;
    let approver = ledger.pair("approver", &["confirm"])?;
    for (slot, original, profile) in PREFERENCES {
        let source = ledger.capture(
            &writer,
            &json!({"session":slot,"source":"preference","role":"user","text":original}),
        )?;
        models.end_session(&writer, &json!({"session":slot}))?;
        let item = submit(
            ledger,
            json!({"kind":"user","slot":slot,"text":profile,"review_required":true}),
            &source["id"],
            original,
        )?;
        let approval = ledger.capture(
            &writer,
            &json!({"session":"review","source":slot,"role":"user",
            "text":"确认采纳这条画像。","proposal":item,"approve":true}),
        )?;
        rpc(
            ledger,
            &approver,
            "proposal.decide",
            &json!({"memory_id":item,"approval_id":approval["id"]}),
        )?;
    }
    for (session, original) in ORIGINALS {
        ledger.capture(
            &writer,
            &json!({"session":session,"source":"note","role":"user","text":original}),
        )?;
        models.end_session(&writer, &json!({"session":session}))?;
    }
    Ok(())
}

fn history(ledger: &Ledger) -> Result<(String, String)> {
    let writer = ledger.pair("history-source", &["capture"])?;
    let mut versions = Vec::new();
    for (n, (valid_at, original, text)) in VERSIONS.into_iter().enumerate() {
        let source = ledger.capture(
            &writer,
            &json!({"session":"history","source":format!("version-{n}"),
            "role":"user","text":original,"occurred_at":valid_at}),
        )?;
        let prior = versions.last().map(|(id, _): &(String, String)| id);
        let draft = json!({"kind":"fact","slot":HISTORY_SLOT,"text":text,"valid_at":valid_at,
            "action":if prior.is_some(){"change"}else{"assert"},"target":prior});
        let item = submit(ledger, draft, &source["id"], original)?;
        owner(ledger, "owner_decide", &json!({"id":item,"accept":true}))?;
        versions.push((
            item,
            source["id"].as_str().ok_or("invalid_receipt")?.to_owned(),
        ));
    }
    Ok((format!("fact:{}", versions[1].0), versions[0].1.clone()))
}

struct Session<'a> {
    ledger: &'a Ledger,
    writer: String,
    name: &'a str,
    number: u32,
}

impl Session<'_> {
    fn draft(
        &mut self,
        options: Value,
        original: Option<&str>,
        occurred: &str,
        decision: Option<bool>,
    ) -> Result<String> {
        let text = original
            .or_else(|| options["text"].as_str())
            .ok_or("invalid_draft")?;
        let source = self.ledger.capture(
            &self.writer,
            &json!({"session":self.name,"source":format!("utterance-{}",self.number),
            "role":"user","text":text,"occurred_at":occurred}),
        )?;
        self.number += 1;
        let item = submit(self.ledger, options.clone(), &source["id"], text)?;
        if let Some(accept) = decision {
            owner(
                self.ledger,
                "owner_decide",
                &json!({"id":item,"accept":accept}),
            )?;
        }
        Ok(item)
    }

    fn fact(&mut self, slot: &str, original: &str) -> Result<String> {
        self.draft(
            json!({"kind":"fact","slot":slot,"text":original,"valid_at":PAST}),
            None,
            PAST,
            Some(true),
        )
    }

    fn revise(
        &mut self,
        slot: &str,
        text: &str,
        action: &str,
        target: &str,
        valid_at: &str,
    ) -> Result<String> {
        self.draft(json!({"kind":"fact","slot":slot,"text":text,"action":action,"target":target,"valid_at":valid_at}), None, LATER, Some(true))
    }

    fn pair(
        &mut self,
        slot: &str,
        original: &str,
        replacement: &str,
        action: &str,
        valid_at: &str,
    ) -> Result<()> {
        let first = self.fact(slot, original)?;
        self.revise(slot, replacement, action, &first, valid_at)?;
        Ok(())
    }

    fn churn(&mut self) -> Result<()> {
        self.draft(
            json!({"kind":"fact","slot":"spruce-active-handoff","text":"云杉展柜交接编号为 YS-608。","valid_at":PAST}),
            Some("YS-608"),
            PAST,
            Some(true),
        )?;
        let slot = "spruce-withdrawn-handoff";
        let mut previous = None;
        for i in 1..=40 {
            let original = format!("云杉展柜当前的交接编号为 OLD-{i:03}。云杉展柜交接编号。");
            let options = json!({"kind":"fact","slot":slot,"text":original,
                "action":if previous.is_none(){"assert"}else{"change"},"target":previous,
                "valid_at":if previous.is_none(){PAST}else{LATER}});
            previous = Some(self.draft(options, None, LATER, Some(true))?);
        }
        self.revise(
            slot,
            "撤回云杉展柜此前测试用的交接编号。",
            "retract",
            &previous.unwrap(),
            LATER,
        )?;
        Ok(())
    }

    fn dispute(&mut self) -> Result<()> {
        let slot = "ginkgo-workshop-receiving-locker";
        let first = self.fact(slot, "银杏工坊收件柜编号为 GX-314。")?;
        let dispute = self.revise(
            slot,
            "银杏工坊收件柜编号有争议，目前未确认。",
            "dispute",
            &first,
            LATER,
        )?;
        if self.name == "resolved" {
            self.revise(
                slot,
                "银杏工坊澄清并确认收件柜编号为 GX-926。",
                "change",
                &dispute,
                LATER,
            )?;
        }
        Ok(())
    }

    fn profile(&mut self) -> Result<()> {
        let slot = "green-grain-album-submission-suffix";
        self.draft(
            json!({"kind":"user","slot":slot,"text":"青禾画册的交稿后缀用 _Q4P。",
            "valid_at":PAST,"review_required":true,"expires_at":(self.name=="expired_profile").then_some(EXPIRES)}),
            None,
            PAST,
            Some(true),
        )?;
        if self.name != "expired_profile" {
            let decision = match self.name {
                "accepted" => Some(true),
                "rejected" => Some(false),
                _ => None,
            };
            self.draft(
                json!({"kind":"user","slot":slot,"text":"青禾画册的交稿后缀用 _N8V。",
                "valid_at":LATER,"review_required":true,"expires_at":(self.name=="expired_proposal").then_some(EXPIRES)}),
                None,
                LATER,
                decision,
            )?;
        }
        Ok(())
    }

    fn expired_fact(&mut self) -> Result<()> {
        let slot = "locust-flower-market-admission-code";
        let first = self.fact(slot, "槐花市集入场编号为 HH-210。")?;
        // Approve the two dependants while their prerequisite still applies.
        let current = self.draft(
            json!({"kind":"fact","slot":slot,"text":"槐花市集入场编号改为 HH-572。",
            "action":"change","target":first,"valid_at":LATER,"expires_at":FUTURE}),
            None,
            LATER,
            Some(true),
        )?;
        let mut approved = vec![first, current.clone()];
        for (kind, slot, text) in [
            (
                "active",
                "locust-flower-market-ticket",
                "提醒我核对槐花市集入场编号 HH-572。",
            ),
            (
                "care",
                "locust-flower-market-check-in",
                "问我槐花市集用 HH-572 入场是否顺利。",
            ),
        ] {
            approved.push(self.draft(
                json!({"kind":kind,"slot":slot,"text":text,"valid_at":BEFORE_EXPIRY,
                "expires_at":FUTURE,"fact_versions":[current]}),
                None,
                BEFORE_EXPIRY,
                Some(true),
            )?);
        }
        // Recreate the old fixture's frozen approval clock for these four
        // generated IDs only. Leave captured source text and production time alone.
        let before = timestamp(BEFORE_EXPIRY)?;
        self.ledger.write(|db| {
            for item in approved {
                let (id, body): (String, String) = db.query_row(
                    "SELECT e.id,e.body FROM evidence e JOIN memories m ON m.approval=e.id
                     WHERE m.id=? AND e.entry='@owner' AND m.state='active'",
                    [&item],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let digest = fingerprint(db, &json!([body, before]))?;
                db.execute(
                    "UPDATE evidence SET occurred=?1,recorded=?1,fingerprint=?2 WHERE id=?3",
                    (&before, digest, &id),
                )?;
                db.execute(
                    "UPDATE memories SET known=?1,decided=?1 WHERE id=?2",
                    (&before, &item),
                )?;
            }
            db.execute(
                "UPDATE memories SET expires=? WHERE id=?",
                (timestamp(EXPIRES)?, current),
            )?;
            Ok(())
        })
    }
}

pub fn seed(ledger: &Ledger, name: &str) -> Result<Option<(String, String)>> {
    if !cases().iter().any(|case| case["name"] == name) {
        return Err("unknown_lifecycle_case".into());
    }
    if ledger.read(|db| {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM evidence) OR EXISTS(SELECT 1 FROM memories)",
            [],
            |r| r.get::<_, bool>(0),
        )?)
    })? {
        return Err("fixture_requires_fresh_ledger".into());
    }
    let models = Models::new(ledger, None)?;
    if matches!(name, "labels" | "locker" | "updated" | "history") {
        controls(ledger, &models)?;
        return (name == "history").then(|| history(ledger)).transpose();
    }
    let writer = ledger.pair("lifecycle-source", &["capture"])?;
    let mut session = Session {
        ledger,
        writer,
        name,
        number: 0,
    };
    match name {
        "change" => session.pair(
            "maple-bridge-rehearsal-meeting-point",
            "枫桥乐团合练集合点在东坪 K17。",
            "枫桥乐团合练集合点改到南院 R82。",
            "change",
            LATER,
        )?,
        "correct" => session.pair(
            "autumn-paulownia-rehearsal-meeting-point",
            "秋桐彩排集合地点为甲门 A13。",
            "改为乙门 B26。",
            "correct",
            PAST,
        )?,
        "future" => session.pair(
            "white-vine-reading-check-in",
            "白藤读书会签到点在竹廊 Z31。",
            "从 2097 年 1 月 1 日起，白藤读书会签到点改到玉亭 Y74。",
            "change",
            FUTURE,
        )?,
        "churn" => session.churn()?,
        "dispute" | "resolved" => session.dispute()?,
        "expired_fact" => session.expired_fact()?,
        "pending" | "accepted" | "rejected" | "expired_profile" | "expired_proposal" => {
            session.profile()?
        }
        _ => return Err("unknown_lifecycle_case".into()),
    }
    models.end_session(&session.writer, &json!({"session":name}))?;
    Ok(None)
}
