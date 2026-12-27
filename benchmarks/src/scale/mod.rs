//! Versioned synthetic inputs and independent receipt checks for evernook-scale.
use evernook_memory::propose;
use evernook_storage::{Ledger, Result, capture_local};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub const BUDGET: usize = 8192;
pub const CASES: [Case; 4] = [Case::Episode, Case::Code, Case::Original, Case::Common];

#[derive(Clone, Copy)]
pub enum Case {
    Episode,
    Code,
    Original,
    Common,
}

impl Case {
    pub fn name(self) -> &'static str {
        match self {
            Self::Episode => "target_episode",
            Self::Code => "exact_code",
            Self::Original => "deep_original",
            Self::Common => "common_term",
        }
    }

    pub fn args(self) -> Value {
        let query = match self {
            Self::Episode => "桂花茶会准备了什么茶叶",
            Self::Code => "陶艺教室的预约编号 JM-735",
            Self::Original => "星桥驿站失物招领处的原话",
            Self::Common => "蓝图整理",
        };
        json!({"query":query,"budget":BUDGET,"egress":true,"deep":matches!(self,Self::Original)})
    }
}

fn statement(index: usize) -> String {
    match index {
        0 => "桂花茶会准备了两盒乌龙茶叶。".into(),
        5 => "陶艺教室的预约编号是 JM-735。".into(),
        7 => "星桥驿站失物招领处在东侧紫藤架下面。".into(),
        _ => {
            let task = ["苗圃巡检", "陶器装箱", "蓝图整理", "展架校对"][index % 4];
            let place = ["南厅", "西苑", "东楼", "北区", "后院", "长廊", "中庭"][index / 4 % 7];
            format!("{task}在{place}进行，完成第{index}批材料的核对。")
        }
    }
}

struct Source {
    number: usize,
    text: String,
    episode: Option<String>,
    start: usize,
}

pub struct Fixture(HashMap<String, Source>);

pub fn seed(book: &Ledger, count: usize) -> Result<Fixture> {
    // One transaction keeps setup independent of fsync speed. Exercise the
    // actual local evidence, citation, materialization and FTS write paths.
    book.write(|db| {
        let mut originals = HashMap::with_capacity(count);
        for number in 0..count {
            let quote = statement(number);
            let prefix = format!("第{}次活动记录。", number / 10);
            let start = prefix.chars().count();
            let text = format!("{prefix}{quote}相关清单已经归档。");
            let event = json!({
                "session": format!("activity-{}", number / 10),
                "source": format!("line-{number}"), "role": "user", "text": text
            });
            let (id, created) = capture_local(db, "@notes", &event)?;
            if !created {
                return Err("duplicate_fixture_source".into());
            }
            let episode = if number % 5 == 0 {
                let draft = json!({
                    "kind": "episode", "slot": format!("activity.{number}"),
                    "text": quote, "materialize": true,
                    "refs": [{"id": id, "start": start, "end": start + quote.chars().count(), "quote": quote}]
                });
                Some(propose(db, &draft)?)
            } else {
                None
            };
            originals.insert(id, Source { number, text, episode, start });
        }
        let counts: (i64, i64, i64, i64) = db.query_row(
            "SELECT (SELECT count(*) FROM evidence WHERE privacy=0 AND hidden=0),
                (SELECT count(*) FROM original_search), (SELECT count(*) FROM memory_search),
                (SELECT count(*) FROM memories m JOIN refs r ON r.memory=m.id
                 WHERE m.kind='episode' AND m.state='active' AND m.privacy=0)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let n = count as i64;
        if counts != (n, n, n / 5, n / 5) || originals.len() != count {
            return Err("invalid_fixture_counts".into());
        }
        Ok(Fixture(originals))
    })
}

impl Fixture {
    fn source(&self, reference: &Value) -> Result<&Source> {
        reference["id"]
            .as_str()
            .and_then(|id| self.0.get(id))
            .ok_or_else(|| "unknown_evidence".into())
    }

    pub fn check(&self, case: Case, packet: &Value) -> Result<usize> {
        let bytes = serde_json::to_vec(packet)?.len();
        if bytes > BUDGET || packet["budget_unit"] != "utf8_bytes" {
            return Err("invalid_byte_budget".into());
        }
        if packet["retrieval"] != "lexical" || !packet["truncated"].is_boolean() {
            return Err("invalid_retrieval".into());
        }
        for layer in ["soul", "user", "active", "care"] {
            if !packet[layer].as_array().is_some_and(Vec::is_empty) {
                return Err("unexpected_memory_layer".into());
            }
        }
        // Heat can change ordering and the tail of a packed response. Check
        // each returned item and the expected hits, independent of position.
        let mut memories = HashSet::new();
        let mut evidence = HashSet::new();
        for item in packet["memories"].as_array().ok_or("missing_memories")? {
            let [reference] = item["sources"]
                .as_array()
                .ok_or("missing_citation")?
                .as_slice()
            else {
                return Err("invalid_citation_count".into());
            };
            let source = self.source(reference)?;
            let quote = statement(source.number);
            if item["kind"] != "episode"
                || item["privacy"] != 0
                || item["id"] != source.episode.as_deref().ok_or("unexpected_episode")?
                || item["text"] != quote
                || reference["start"] != source.start
                || reference["end"] != source.start + quote.chars().count()
                || !memories.insert(source.number)
            {
                return Err("invalid_episode".into());
            }
        }
        for item in packet["evidence"].as_array().ok_or("missing_evidence")? {
            let source = self.source(item)?;
            if item["kind"] != "original"
                || item["role"] != "user"
                || item["privacy"] != 0
                || item["text"] != source.text
                || !evidence.insert(source.number)
            {
                return Err("invalid_original".into());
            }
        }
        let hit = match case {
            Case::Episode => memories.contains(&0),
            Case::Code => memories.contains(&5) && evidence.contains(&5),
            Case::Original => evidence.contains(&7),
            Case::Common => {
                memories
                    .iter()
                    .filter(|&&n| statement(n).contains("蓝图整理"))
                    .count()
                    >= 2
            }
        };
        if !hit {
            return Err("missing_expected_hit".into());
        }
        Ok(bytes)
    }
}
