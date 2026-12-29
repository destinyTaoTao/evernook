//! Resolve a narrow, explicit question to a current version first. Never
//! put a superseded fact into ordinary recall or guess a slot from its name.
use super::{
    Originals, Source,
    situated::{complete_source, destination, meeting, meeting_followup, same_day},
};
use crate::{
    fact_key,
    packet::{add, size},
    record::Record,
    visibility::Scope,
};
use evernook_storage::{Result, lexical::normalize};
use serde_json::{Value, json};

struct Request {
    time: bool,
    original: bool,
    quotes: bool,
}

impl Request {
    fn parse(query: &str) -> Option<Self> {
        if query.is_ascii() || query.chars().take(65).count() > 64 {
            return None;
        }
        let query = normalize(query);
        let pattern = re!(r"(?x)^
            (?:请问|请|帮我查一下|帮我查|请帮我查一下)?
            (?:(?:我们|大家|咱们),?)?
            (?:
              (?:上一次|这次)?(?:变更|调整|改动|改|换)(?:安排|计划|地方|地点|位置|时间)?(?:之|以)?前,?
                (?:大家|我们|咱们)?(?:原本|原来|原定|本来|当时)?
              | (?:原来|最初|原先|上一版|原本|原定)(?:的)?
            )
            (?:约好?|定好?)?
            (?:
              (?P<where>(?:集合|碰头|见面|会合|汇合)(?:地点|点|处|位置)?(?:原定|定)?(?:是|在)?哪(?:儿|里|个门)
                |(?:要|应该|是)?(?:去|在)哪(?:儿|里|个门)?(?:集合|碰头|见面|会合|汇合)?)
              |(?P<when>(?:集合|碰头|见面|会合|汇合)时间(?:是|在)?几[点时]
                |(?:要|是|在)?几点(?:集合|碰头|见面|会合|汇合))
            )(?:啊|呢)?[?,。]?
            (?P<quote>(?:请|并|也)?(?:附上|给我|带上|引用|给出)(?:当时的?)?(?:原话|原文|原句)[。?]?)?$");
        let parts = pattern.captures(&query)?;
        let time = parts.name("when").is_some();
        // A different attribute, or an unspecified trip without a changed
        // plan, does not identify this meeting.
        if time && re!(r"地点|位置|地方").is_match(&query)
            || !time && query.contains("时间")
            || !re!(r"集合|见面|碰头|会合|汇合|安排|计划|地点|地方|位置").is_match(&query)
        {
            return None;
        }
        Some(Self {
            time,
            original: re!(r"原来|原本|原先|最初|原定|本来").is_match(&query),
            quotes: parts.name("quote").is_some(),
        })
    }

    fn value<'a>(&self, text: &'a str) -> Option<&'a str> {
        if self.time {
            return re!(
                r"(?x)^(?:今天的?)?(?:我们|大家|咱们)?(?:集合|碰头|见面|会合|汇合)时间
                (?:现在)?(?:改为|改到|改在|定在|是|在|为)
                (?P<at>(?:上午|下午|早上|晚上)?(?:(?:[01]?[0-9]|2[0-3]):[0-5][0-9]|
                (?:[01]?[0-9]|2[0-3]|十[一二]?|[一二两三四五六七八九])点半?))[。.]?$"
            )
            .captures(text)?
            .name("at")
            .map(|m| m.as_str());
        }
        destination(text)
    }

    fn supported(&self, scope: &Scope<'_>, row: &Record, prior: bool) -> Result<Option<Source>> {
        let Some(source) = complete_source(scope, row)? else {
            return Ok(None);
        };
        let normalize_plan = |text: &str| {
            let plan = normalize(text);
            if prior {
                plan.replace("原定在", "定在").replace("时间原定", "时间是")
            } else {
                plan
            }
        };
        let body = normalize_plan(&row.body);
        let Some(value) = self.value(&body) else {
            return Ok(None);
        };
        if self.value(&normalize_plan(&source.body)) != Some(value) {
            return Ok(None);
        }
        let relative_day = re!(r"今天|今日");
        if ((!prior || relative_day.is_match(&body) || relative_day.is_match(&source.body))
            && !same_day(scope, &source)?)
            || (!prior && meeting_followup(scope, &source, value)?)
        {
            return Ok(None);
        }
        Ok(Some(source))
    }

    fn current(&self, scope: &Scope<'_>) -> Result<Option<(Record, Source)>> {
        let Some(row) = meeting(scope)? else {
            return Ok(None);
        };
        if row.action != "change" {
            return Ok(None);
        }
        Ok(self.supported(scope, &row, false)?.map(|src| (row, src)))
    }
}

// A prior question can mention this meeting without changing it. Ignore
// only complete, narrowly recognized questions, never a trailing statement.
pub(super) fn lookup(text: &str) -> bool {
    Request::parse(text).is_some()
        || re!(r"(?x)^(?:我们|大家|咱们)?
        (?:集合|见面|会合|汇合|碰头)(?:地点|点|位置|时间)?(?:目前|现在|今天)?
        (?:是|在)?(?:哪(?:个门|里|儿)|几[点时])[?]$")
        .is_match(&normalize(text))
}

impl Originals<'_> {
    pub fn history_hint(&self, scope: &Scope<'_>, packet: &mut Value) -> Result<()> {
        if packet["truncated"] != false {
            return Ok(());
        }
        let Some(request) = Request::parse(self.query) else {
            return Ok(());
        };
        let Some((row, source)) = request.current(scope)? else {
            return Ok(());
        };
        if self.skipped.contains(&source.id) {
            return Ok(());
        }
        let mut facts = packet["memories"]
            .as_array()
            .ok_or("invalid_context")?
            .iter()
            .enumerate()
            .filter(|(_, row)| row["kind"] == "fact");
        if let Some((i, shown)) = facts.next() {
            if shown["id"] == row.id && facts.next().is_none() {
                packet["memories"][i]["check_previous"] = Value::Bool(true);
                if size(packet) > self.access.budget {
                    packet["memories"][i]
                        .as_object_mut()
                        .unwrap()
                        .remove("check_previous");
                }
            }
        } else {
            let mut item = row.item(scope.db)?;
            item["check_previous"] = Value::Bool(true);
            let limit = self.access.budget.min(size(packet) + 1024);
            add(packet, "memories", item, limit, limit, true, 1);
        }
        Ok(())
    }
}

/// The caller may only follow a single marked, visible current key. The
/// second read rechecks the same request and anchor in its own snapshot.
pub fn previous_request(query: &str, packet: &Value) -> Option<Value> {
    let request = Request::parse(query)?;
    if packet["truncated"] != false {
        return None;
    }
    let mut rows = packet["memories"]
        .as_array()?
        .iter()
        .filter(|row| row["kind"] == "fact");
    let row = rows.next()?;
    if row["action"] != "change"
        || row["check_previous"] != true
        || rows.next().is_some()
        || request.value(&normalize(row["text"].as_str()?)).is_none()
    {
        return None;
    }
    Some(
        json!({"slot":fact_key(row)?,"previous":true,"previous_for":query,
        "include_quotes":request.quotes,"egress":true,"budget":8192}),
    )
}

pub(crate) fn allows(
    scope: &Scope<'_>,
    query: &str,
    key: &str,
    row: &Record,
    prior: &Record,
    quotes: bool,
) -> Result<bool> {
    let Some(request) = Request::parse(query) else {
        return Ok(false);
    };
    if quotes && !request.quotes
        || key.strip_prefix("fact:") != Some(row.id.as_str())
        || row.target.as_deref() != Some(prior.id.as_str())
        // A correction may repair the very first plan. An intervening
        // change, including a later corrected change, is not the original.
        || request.original && (prior.action=="change" || crate::record::exists(scope.db,
            "SELECT 1 FROM memories WHERE kind='fact' AND slot=?1 AND state='active' AND valid<?2",
            (&prior.slot, &prior.valid))?)
        || !matches!(prior.action.as_str(), "assert" | "change" | "correct")
    {
        return Ok(false);
    }
    Ok(request
        .current(scope)?
        .is_some_and(|(current, _)| current.id == row.id)
        && request.supported(scope, prior, true)?.is_some())
}
