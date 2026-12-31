//! A fallback for implicit requests with no lexical evidence. A cue may
//! select one approved citation or point at a visible, confirmed meeting.
use super::{Originals, Source};
use crate::{
    citations::available_with_body,
    han_bigrams,
    packet::Packet,
    prior_codes,
    projection::projection,
    record::{Record, by_id, spans},
    source_span,
    visibility::Scope,
};
use chrono::{DateTime, Duration, Local, SecondsFormat};
use evernook_storage::{
    Result,
    lexical::{normalize, query_expression},
};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::Value;

enum Cue<'a> {
    Practice {
        family: &'static Regex,
        named: Option<&'a str>,
    },
    Agenda,
    Arrival,
}

const ASK: &str = r"请|麻烦|劳驾|帮我|帮忙|替我|带我|陪我|咱们|咱俩|和我|我们|一起";
const FILLER: &str = r"可以|能|一下|好吗|行吗|[我你了先再的吧呢吗\s,.?!。]";
const TODAY: &str = r"今天|今日|现在";
const TASK: &str = r"催|待办|提醒";
const LIST: &str = r"哪些|哪几|什么|清单|列表";
const SOON: &str = r"快|马上|轮到|即将|临近|就要|待会儿?|等会儿?|一会儿?";
const PRACTICE: &str = r"排练|彩排|试讲|预演|演练|练习|模拟";
const RUN: &str = r"(?:走|练|过|试)(?:一遍|一次|一下|一轮)|练练";
const TALK: &str = r"上台|登台|开讲|发言|讲话|演讲|致辞";
const SPECIFIC: &str = r"试讲|演示|汇报|路演|宣讲|答辩";
const INTERVIEW: &str = r"面试|面谈|应聘";
const MEETING: &str = "集合 碰头 会合 汇合 见面";

fn overlapping(a: &str, b: &str) -> bool {
    !han_bigrams(a, false).is_disjoint(&han_bigrams(b, false))
}

pub(crate) fn is_cue(query: &str) -> bool {
    Cue::detect(&normalize(query)).is_some()
}

impl<'a> Cue<'a> {
    fn detect(query: &'a str) -> Option<Self> {
        if query.is_ascii() || query.chars().count() > 64 {
            return None;
        }
        // Match the complete request. Unexplained qualifiers, a different
        // subject, a negation or a second task should not trigger a link.
        if re!(r"(?x) ^(?:我|我们|咱们)(?:已经|刚刚?|刚才)?(?:下了?(?:地铁|公交车?|火车|车)|到站|出了?站)了?
            [,。\x20]*(?:然后|下一步|接下来|现在)?(?:我|我们)?(?:应该|该|要|得)?
            (?:(?:往|朝|向)哪(?:里|儿|边|个方向)?(?:去|走)|去(?:哪里|哪儿)(?:集合|碰头|会合))
            (?:啊|呢)?[?。]?$").is_match(query) {
            return Some(Self::Arrival);
        }
        if re!(TODAY).is_match(query) && re!(TASK).is_match(query) && re!(LIST).is_match(query) {
            let agenda = re!(&format!(
                r"^(?:{TODAY}|{TASK}|{LIST}|{ASK}|{FILLER}|需要|还有|看看|列出|事情|事项|[要做办有得该把列事项件])+$"
            ));
            return (agenda.is_match(query) && !re!(r"催你|提醒你|我催|我提醒").is_match(query))
                .then_some(Self::Agenda);
        }
        if !re!(SOON).is_match(query)
            || !re!(ASK).is_match(query)
            || !re!(r"我|咱").is_match(query)
            || query.contains('你')
            || !(re!(PRACTICE).is_match(query) || re!(RUN).is_match(query))
        {
            return None;
        }
        let practice = re!(&format!(
            r"^(?:{SOON}|{TALK}|{SPECIFIC}|{INTERVIEW}|{ASK}|{FILLER}|{PRACTICE}|{RUN}|一轮|一次|一遍|[该到要就去])+$"
        ));
        if !practice.is_match(query) {
            return None;
        }
        let talk = re!(&format!("{TALK}|{SPECIFIC}"));
        let interview = re!(INTERVIEW);
        let family = match (talk.is_match(query), interview.is_match(query)) {
            (true, false) => talk,
            (false, true) => interview,
            _ => return None,
        };
        let mut names = re!(SPECIFIC).find_iter(query);
        let named = names.next().map(|m| m.as_str());
        names
            .next()
            .is_none()
            .then_some(Self::Practice { family, named })
    }

    fn matches(&self, body: &str) -> bool {
        match self {
            Self::Practice { family, named } => {
                family.is_match(body)
                    && re!(PRACTICE).is_match(body)
                    && named.is_none_or(|name| body.contains(name))
            }
            Self::Agenda | Self::Arrival => false,
        }
    }

    fn select(&self, scope: &Scope<'_>, packet: &Value) -> Result<Option<Record>> {
        // search::recent caps each layer at 40. A full page cannot show
        // whether a competing activity fell just outside that window.
        let items = packet["active"].as_array().ok_or("invalid_context")?;
        if items.len() >= 40 {
            return Ok(None);
        }
        if matches!(self, Self::Agenda) {
            return reminder(scope);
        }
        if matches!(self, Self::Arrival) {
            return meeting(scope);
        }
        let mut matches = items
            .iter()
            .filter(|item| item["text"].as_str().is_some_and(|body| self.matches(body)));
        let Some(id) = matches.next().and_then(|item| item["id"].as_str()) else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Ok(None);
        }
        by_id(scope.db, id)
    }

    fn supported(
        &self,
        scope: &Scope<'_>,
        packet: &Value,
        record: &Record,
        source: &Source,
    ) -> Result<bool> {
        if !same_day(scope, source)? {
            return Ok(false);
        }
        let text = normalize(&source.body);
        let cue = match self {
            Self::Arrival => {
                let fact = normalize(&record.body);
                let Some(place) = destination(&fact) else {
                    return Ok(false);
                };
                if destination(&text) != Some(place) {
                    return Ok(false);
                }
                return Ok(!meeting_followup(scope, source, place)?);
            }
            Self::Practice { family, .. } => {
                // A task label alone is not an instruction. Require the
                // activity first, then one short directive with no change
                // of subject. The summary must name the very same activity.
                let prefix = re!(&format!(
                    r"^(?:我的?)?(?P<label>(?:{TALK}|{SPECIFIC}|{INTERVIEW})(?:{PRACTICE})|(?:{PRACTICE})(?:{TALK}|{SPECIFIC}|{INTERVIEW})|试讲)(?:时|里)?"
                ));
                let Some(parts) = prefix.captures(&text) else {
                    return Ok(false);
                };
                let label = &parts["label"];
                let Some(subject) = family.find(label) else {
                    return Ok(false);
                };
                let directive = &text[parts[0].len()..];
                if !self.matches(label)
                    || !planned(&normalize(&record.body), subject.as_str())
                    || !instruction(directive)
                {
                    return Ok(false);
                }
                label.to_owned()
            }
            Self::Agenda => {
                // Explicitly addressed to the speaker. Only a single short
                // errand fits: no other recipient or trailing clause.
                let pause = re!(r"(?x)^(?:今天|今日|这周|本周|本星期|这个星期)
                    (?:请|你|先|都|暂时)*(?P<action>暂停|暂缓|取消|停止|别再?|不要再?|不用再?)
                    (?:提醒|催)我(?:去)?(?P<task>(?:归还|送还|续订|购买|取回|缴纳|提交|支付|[买取拿寄还换交领办送填签缴借退订])
                    (?:[\p{Han}&&[^不没了]]{1,2}|\p{Han}{2}[单表票证卡件费]))[。!]?$");
                let Some(pause) = pause.captures(&text) else {
                    return Ok(false);
                };
                let task = &pause["task"];
                if task.chars().count() > 4
                    || re!(r"恢复|改为|重新|明天|下周").is_match(&record.body)
                    || packet["active"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|r| r["text"].as_str().is_some_and(|s| overlapping(s, task)))
                {
                    return Ok(false);
                }
                format!("{} {task}", &pause["action"])
            }
        };
        Ok(!followup(scope, source, &cue, None)?)
    }
}

// A bare arrival does not name an event. Count competing current plans
// before checking their wording, rather than picking the latest fact.
pub(super) fn meeting(scope: &Scope<'_>) -> Result<Option<Record>> {
    // An update may say only "改去北门". Earlier words can identify a
    // competing slot but only current facts may supply the destination.
    // Pending proposals have no FTS row; check their own text too.
    let sql = format!(
        "{}, meetings AS (SELECT m.slot FROM memory_search s CROSS JOIN memories m
            ON s.rowid=m.seq WHERE memory_search MATCH ?4 AND ({}))
        SELECT * FROM classified WHERE status IN ('current','pending') AND
            ((kind IN ('fact','active','episode')
               AND (instr(body,'集合') OR instr(body,'碰头') OR instr(body,'会合')
                    OR instr(body,'汇合') OR instr(body,'见面')))
             OR (kind='fact' AND slot IN meetings)) LIMIT 2",
        projection(scope.db)?,
        crate::search::alias_filter()
    );
    let mut stmt = scope.db.prepare_cached(&sql)?;
    let mut rows = stmt.query((
        scope.ceiling,
        scope.at,
        scope.exclude,
        query_expression(MEETING, false),
    ))?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let plan = Record::from_row(row)?;
    Ok((plan.kind == "fact" && plan.state == "active" && rows.next()?.is_none()).then_some(plan))
}

pub(super) fn destination(text: &str) -> Option<&str> {
    let clause = re!(r"(?x) ^(?:安排(?:刚刚?|又)?(?:变|改|调整)了,)?
        (?:(?:今天|今日|这次)(?:的)?)?(?:(?:我们|大家|咱们)的?)?
        (?:集合|见面|碰头|会合|汇合)(?:地点|位置|点|处)?
        (?:现在|目前|刚刚?)?(?:改为|改到|改在|换到|定在|在|是|为)
        (?P<place>[\p{Han}0-9]{1,5}(?:入口|出口|广场|大厅|门|站|桥|亭|楼|馆|厅))[。.]?$");
    let place = clause.captures(text)?.name("place")?.as_str();
    let uncertain = re!(r"(?x) [或和与及至到往非不没再否别待家周的]
        | 取消|原来|可能|备选|附近|还是|改[在到为]|[昨明后]天|星期|礼拜|上午|下午|晚上
        | 门.+门$|广场.+广场$");
    (!uncertain.is_match(place)).then_some(place)
}

// The approved plan must name the same activity and express a pending
// task. Do not infer ownership from an arbitrary sentence about a speaker.
fn planned(body: &str, subject: &str) -> bool {
    let plan = re!(&format!(
        r"(?x)^(?:(?:待办:|准备|安排|计划|参加|一起|做)[\p{{Han}}&&[^的]]{{0,3}})?
        (?P<label>(?:{TALK}|{SPECIFIC}|{INTERVIEW})(?:{PRACTICE})|(?:{PRACTICE})(?:{TALK}|{SPECIFIC}|{INTERVIEW})|试讲)$"
    ));
    let (name, rest) = body.split_once(',').unwrap_or((body, ""));
    plan.captures(name.trim_end_matches('。'))
        .is_some_and(|p| p["label"].contains(subject))
        && (rest.is_empty() || instruction(rest))
}

// Keep only a simple request for rehearsal feedback. Each clause must
// describe the feedback itself, excluding narratives, quotes and material
// logistics. Reject additional sentences instead of clipping them.
fn instruction(text: &str) -> bool {
    let text = text.strip_suffix(['。', '!']).unwrap_or(text);
    let command = re!(r"(?x)^(?:(?:等|让)(?:我)?\p{Han}{1,3}再|\p{Han}不\p{Han})?
        (?:请|帮我|专门|每次|优先|重点|只|先|再|最后|不){0,3}
        (?:朗读|读|提|说|校对|复盘|复述|检查|看|听|挑|问|标注|指出|评价|省略|反馈|打分|注意|计时)
        (?:[一二两三四五](?:遍|次|个|处|项|道|条))?(?:最\p{Han}{1,4}的)?
        (?:[\p{Han}&&[^不没了误]]{0,2}|\p{Han}{1,2}(?:衔接|过渡|结构|逻辑|节奏|表达))$");
    let mut clauses = text.split(',');
    clauses.clone().count() <= 3 && clauses.all(|c| command.is_match(c))
}

// Look up only literal pairs from the cited activity or paused errand.
// A newer instruction may name just the action, even in a different session.
pub(super) fn meeting_followup(scope: &Scope<'_>, source: &Source, value: &str) -> Result<bool> {
    // A detour or a reschedule may omit the subject across sessions.
    let cue = format!(
        "{MEETING} {value} 改去 改到 改在 改为 改成 改约 换到 取消 解散 改期 推迟 延后 提前"
    );
    followup(scope, source, &cue, Some(value))
}

fn followup(scope: &Scope<'_>, source: &Source, cue: &str, plan: Option<&str>) -> Result<bool> {
    let pairs = han_bigrams(cue, false);
    if pairs.is_empty() || pairs.len() > 24 {
        return Ok(true);
    }
    let mut words = String::with_capacity(pairs.len() * 7);
    for (i, (a, b)) in pairs.into_iter().enumerate() {
        if i > 0 {
            words.push(' ');
        }
        words.push(a);
        words.push(b);
    }
    let mut expression = query_expression(&words, false);
    if let Some(value) = plan.filter(|s| s.contains(|c: char| c.is_ascii_digit())) {
        expression.push_str(&format!(" OR ({})", query_expression(value, true)));
    }
    let lookup = |s: &str| plan.is_some() && super::history::lookup(s);
    let mut matched = scope.db.prepare_cached(
        "SELECT CASE WHEN length(e.body)<=160 THEN e.body END
        FROM original_search s CROSS JOIN evidence e ON s.rowid=e.rowid
        WHERE original_search MATCH ?1 AND e.role='user' AND e.hidden=0 AND e.privacy<=?2
        AND e.id IS NOT ?3 AND e.id<>?4 AND e.occurred>=?5 LIMIT 9",
    )?;
    let mut hits = matched.query((
        expression,
        scope.ceiling,
        scope.exclude,
        &source.id,
        &source.occurred,
    ))?;
    let mut checked = 0;
    while let Some(row) = hits.next()? {
        checked += 1;
        if checked > 8 || !row.get::<_, Option<String>>(0)?.is_some_and(|s| lookup(&s)) {
            return Ok(true);
        }
    }
    // An update in the same thread can refer to the previous instruction
    // without naming its subject. Review as a separate episode does not
    // clear that ambiguity. Limit inspection to eight short, authorized
    // turns. A longer or unresolved tail is grounds to abstain.
    let sql = format!(
        "{} SELECT CASE WHEN length(e.body)<=160 THEN e.body END, EXISTS(
             SELECT 1 FROM refs r CROSS JOIN classified m ON m.id=r.memory
             WHERE r.evidence=e.id AND m.state='active' AND m.approval IS NOT NULL)
           FROM evidence e
         WHERE e.entry=?4 AND e.session=?5 AND e.branch=?6
         AND e.role='user' AND e.hidden=0 AND e.privacy<=?1 AND e.id IS NOT ?3
         AND e.id<>?7 AND e.occurred>=?8
         AND NOT EXISTS(SELECT 1 FROM approval_intents a WHERE a.evidence=e.id) LIMIT 9",
        projection(scope.db)?
    );
    let mut stmt = scope.db.prepare_cached(&sql)?;
    let mut rows = stmt.query((
        scope.ceiling,
        scope.at,
        scope.exclude,
        &source.entry,
        &source.session,
        &source.branch,
        &source.id,
        &source.occurred,
    ))?;
    let change = re!(r"撤销|撤回|作废|无效|刚才|先前|早先|之前|上述|[上前这那][个条项次份段面]");
    for _ in 0..8 {
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        let Some(body) = row.get::<_, Option<String>>(0)? else {
            return Ok(true);
        };
        if !lookup(&body) && (!row.get::<_, bool>(1)? || change.is_match(&body)) {
            return Ok(true);
        }
    }
    Ok(rows.next()?.is_some())
}

// A recent, reviewed exception may qualify a daily overview. Do not decide
// between several reminder changes or revive an old relative date on import.
fn reminder(scope: &Scope<'_>) -> Result<Option<Record>> {
    let since = (DateTime::parse_from_rfc3339(scope.at).map_err(|_| "invalid_timestamp")?
        - Duration::days(1))
    .to_rfc3339_opts(SecondsFormat::Micros, false);
    let sql = format!(
        "{} SELECT * FROM visible WHERE kind='episode' AND decided>=?4
        AND (instr(body,'提醒') OR instr(body,'催办')) LIMIT 2",
        projection(scope.db)?
    );
    let mut stmt = scope.db.prepare_cached(&sql)?;
    let mut rows = stmt.query((scope.ceiling, scope.at, scope.exclude, since))?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let candidate = Record::from_row(row)?;
    Ok(rows.next()?.is_none().then_some(candidate))
}

pub(super) fn same_day(scope: &Scope<'_>, source: &Source) -> Result<bool> {
    // Use the original offset if recorded. For an untimed local utterance,
    // capture used the same instant for occurrence and recording.
    let stamp = scope
        .db
        .query_row(
            "SELECT c.local_at FROM evidence e LEFT JOIN evidence_clock c ON c.evidence=e.id
         WHERE e.id=?1 AND (c.local_at IS NOT NULL OR e.occurred=e.recorded)",
            [&source.id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?;
    let Some(local) = stamp else { return Ok(false) };
    let at = DateTime::parse_from_rfc3339(scope.at).map_err(|_| "invalid_timestamp")?;
    let Ok(then) = DateTime::parse_from_rfc3339(local.as_ref().unwrap_or(&source.occurred)) else {
        return Ok(false);
    };
    Ok(then <= at
        && if local.is_some() {
            then.date_naive() == at.with_timezone(then.offset()).date_naive()
        } else {
            then.with_timezone(&Local).date_naive() == at.with_timezone(&Local).date_naive()
        })
}

pub(super) fn complete_source(scope: &Scope<'_>, row: &Record) -> Result<Option<Source>> {
    if row.approval.is_none() {
        return Ok(None);
    }
    let refs = spans(scope.db, &row.id)?;
    let [r] = refs.as_slice() else {
        return Ok(None);
    };
    if r.start != 0 || r.end > 160 {
        return Ok(None);
    }
    let Some(source) = Source::by_id(scope, &r.id)? else {
        return Ok(None);
    };
    // An excerpt could discard a negation or change the meaning.
    Ok((source.role == "user"
        && source.occurred.as_str() <= scope.at
        && r.end == source.body.chars().count()
        && source_span(&source.body, 0, r.end, true).is_ok_and(|t| t == source.body)
        && prior_codes(&normalize(&source.body)).is_empty())
    .then_some(source))
}

impl Originals<'_> {
    pub fn situated(&self, scope: &Scope<'_>, packet: &mut Packet) -> Result<()> {
        if !self.access.egress
            || packet.value()["truncated"] != false
            || !packet.layer("evidence").is_empty()
            || !self.originals.is_empty()
        {
            return Ok(());
        }
        let query = normalize(self.query);
        let Some(cue) = Cue::detect(&query) else {
            return Ok(());
        };
        let Some(row) = cue.select(scope, packet.value())? else {
            return Ok(());
        };
        let Some(source) = complete_source(scope, &row)? else {
            return Ok(());
        };
        if self.skipped.contains(&source.id)
            || !cue.supported(scope, packet.value(), &row, &source)?
        {
            return Ok(());
        }
        let total = self.access.budget.min(packet.bytes() + 1024);
        // A revision may confirm the new place while the wording of its
        // original is ineligible for automatic disclosure. Keep that boundary.
        let quotable = available_with_body(scope, &source.id, Some(&source.body), &[])?.is_none();
        let arrival = matches!(cue, Cue::Arrival);
        if arrival {
            let mut item = row.item(scope.db)?;
            item["possible_destination"] = Value::Bool(true);
            if !packet.add("memories", item, total, total, true, 1) {
                return Ok(());
            }
        }
        if quotable && !packet.add("evidence", source.item(false), total, total, true, 1) && arrival
        {
            // Never spend a tight budget on just half of a suggested pair.
            packet.pop("memories");
        }
        Ok(())
    }
}
