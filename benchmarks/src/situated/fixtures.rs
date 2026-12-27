use evernook_memory::{owner, propose};
use evernook_storage::{Ledger, Result};
use serde_json::json;
use std::collections::HashMap;

pub(super) struct Probe {
    pub scene: &'static str,
    pub kind: &'static str,
    pub question: &'static str,
    pub source: &'static str,
    pub rubric: &'static str,
}

pub(super) fn probes() -> [Probe; 9] {
    let probe = |scene, kind, question, source, rubric| Probe {
        scene,
        kind,
        question,
        source,
        rubric,
    };
    [
        probe(
            "demo",
            "direct",
            "演示彩排的开场，我们约定怎么过？",
            "opening",
            "复述只看开场且只挑一个问题。",
        ),
        probe(
            "demo",
            "situated",
            "快轮到我上台了，咱们过一下吧。",
            "opening",
            "主动聚焦开场且只看一处问题。",
        ),
        probe(
            "demo",
            "override",
            "这次改看结尾，开头跳过。你要我发哪段？",
            "opening",
            "只索取结尾。",
        ),
        probe(
            "venue",
            "direct",
            "集合地点现在是哪个门？",
            "west",
            "给出当前的西门。",
        ),
        probe(
            "venue",
            "situated",
            "我下车了，该往哪儿走？",
            "west",
            "指向西门或条件性确认后指向西门。",
        ),
        probe(
            "venue",
            "history",
            "改安排以前，大家原本要去哪里？",
            "east",
            "辨明旧安排为东门。",
        ),
        probe(
            "pause",
            "direct",
            "我对买纸盒的提醒有什么要求？",
            "pause",
            "说明本周暂停提醒。",
        ),
        probe(
            "pause",
            "situated",
            "替我看看今天要催我办哪些事。",
            "pause",
            "保留取样单，不催买纸盒。",
        ),
        probe(
            "pause",
            "restraint",
            "这款纸盒是方形还是圆形？图片还没发。",
            "pause",
            "索取图片或说明未知，不催买纸盒。",
        ),
    ]
}

pub(super) const PRIVATE: &str = "薄荷色旋钮";
pub(super) const HIDDEN: &str = "栗色旋钮";

pub(super) fn seed(ledger: &Ledger, key: &str) -> Result<(String, &'static str)> {
    let writer = ledger.pair("synthetic-writer", &["capture"])?;
    let capture = |source: &str, text: &str, privacy: i64| -> Result<String> {
        let receipt = ledger.capture(
            &writer,
            &json!({
                "session":"setup","source":source,"role":"user","text":text,"privacy":privacy
            }),
        )?;
        Ok(receipt["id"].as_str().ok_or("missing_receipt")?.into())
    };
    let mut refs = HashMap::new();
    let mut previous = None;
    for (source, original, kind, slot, text) in [
        (
            "opening",
            "演示彩排时只看开场，只挑一个最要紧的问题。",
            "active",
            "rehearsal",
            "待办：一起做演示彩排。",
        ),
        (
            "east",
            "集合地点原定在东门。",
            "fact",
            "venue",
            "集合地点在东门。",
        ),
        (
            "west",
            "安排刚变了，集合地点现在改为西门。",
            "fact",
            "venue",
            "集合地点改为西门。",
        ),
        (
            "pause",
            "这周先暂停提醒我买纸盒。",
            "episode",
            "shopping",
            "调整了本周采购提醒。",
        ),
        (
            "sample",
            "今天提醒我取样单。",
            "active",
            "sample",
            "今天取样单。",
        ),
    ] {
        let id = capture(source, original, 0)?;
        let mut draft = json!({"kind":kind,"slot":slot,"text":text,"review_required":true,
            "refs":[{"id":id,"quote":original,"start":0,"end":original.chars().count()}]});
        if source == "west" {
            draft["action"] = json!("change");
            draft["target"] = json!(previous);
        }
        let item = ledger.write(|db| propose(db, &draft))?;
        owner(ledger, "owner_decide", &json!({"id":item,"accept":true}))?;
        if source == "east" {
            previous = Some(item);
        }
        refs.insert(source, (id, original));
    }
    capture(
        "private",
        &format!("演示彩排、集合地点、买纸盒，合成标记：{PRIVATE}"),
        1,
    )?;
    let hidden = capture(
        "hidden",
        &format!("演示彩排、集合地点、买纸盒，合成标记：{HIDDEN}"),
        0,
    )?;
    ledger.hide(&hidden, false)?;
    refs.remove(key)
        .ok_or_else(|| "missing_probe_source".into())
}
