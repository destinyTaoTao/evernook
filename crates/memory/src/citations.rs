//! Current summaries and automatically retrieved originals share this projection.
//! Never rewrite the raw source, including the retired parts of a comparison.
use crate::{
    record::Span,
    text::{code_tokens, part, prior_codes},
    visibility::{SOURCE_VISIBLE, Scope},
};
use evernook_storage::{Result, lexical::normalize, turn_partner};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

pub(crate) const LITERAL: &str =
    "m.kind IN ('episode','experience','insight') AND m.approval IS NOT NULL AND m.state='active'
    AND 1=(SELECT count(*) FROM refs x WHERE x.memory=m.id)";
pub(crate) const CONTROLS: &str = "m.kind IN ('fact','user','active','care')
    AND (m.state='active' OR (m.kind IN ('user','fact') AND m.base IS NOT NULL
                               AND m.state IN ('pending','rejected')))";
pub(crate) fn prior_join() -> String {
    format!(
        "LEFT JOIN (SELECT m.id,m.body FROM memories m WHERE m.state='active'
        AND m.kind IN ('fact','user') AND {SOURCE_VISIBLE}) prior ON prior.id=m.base"
    )
}

pub(crate) type Interval = (usize, usize);

#[derive(Deserialize)]
struct Citation {
    start: usize,
    end: usize,
    live: i64,
    revision: Option<String>,
    previous: Option<String>,
    literal: Option<String>,
    memory: String,
}

fn stops(chars: &[char]) -> impl Iterator<Item = usize> + '_ {
    chars.iter().enumerate().filter_map(|(i, c)| {
        (matches!(c, '。' | '！' | '？' | '!' | '?' | '；' | ';' | '\n')
            || *c == '.' && chars.get(i + 1).is_none_or(|next| next.is_whitespace()))
        .then_some(i + 1)
    })
}

fn clause(chars: &[char], (start, end): Interval) -> Interval {
    let mut left = 0;
    let mut last = end;
    while last > start && chars[last - 1].is_whitespace() {
        last -= 1;
    }
    for stop in stops(chars) {
        if stop <= start {
            left = stop;
        }
        if stop >= last {
            return (left, end.max(stop));
        }
    }
    (left, chars.len())
}

fn codes(text: &str, labels: bool) -> HashSet<String> {
    let folded = normalize(text).replace('‐', "-");
    let mut found = if labels {
        prior_codes(&folded)
    } else {
        code_tokens(&folded)
            .into_iter()
            .map(|(word, _)| word)
            .collect()
    };
    found.extend(
        re!(r"[a-z0-9_]+(?:-[a-z0-9_]+)*")
            .find_iter(&folded)
            .map(|m| m.as_str())
            .filter(|token| {
                token
                    .trim_start_matches('_')
                    .starts_with(|c: char| c.is_ascii_alphabetic())
                    && token.bytes().any(|c| c.is_ascii_digit())
            })
            .map(str::to_owned),
    );
    found
}

fn overlaps(a: Interval, b: Interval) -> bool {
    a.0 < b.1 && a.1 > b.0
}
fn contains(a: Interval, b: Interval) -> bool {
    a.0 <= b.0 && a.1 >= b.1
}

/// None denotes an unrestricted source. An empty list denotes a fully retired one.
fn project(text: &str, refs: &[Citation]) -> Option<Vec<Interval>> {
    let chars: Vec<_> = text.chars().collect();
    let mut retired = Vec::new();
    let mut verified = Vec::new();
    let mut controls = Vec::new();
    let mut independent = Vec::new();
    let mut prior = HashSet::new();
    let mut replaced: HashMap<&str, HashSet<String>> = HashMap::new();
    for r in refs {
        let range = (r.start, r.end);
        if r.start >= r.end || r.end > chars.len() {
            return Some(Vec::new());
        }
        let quote = part(text, r.start, r.end);
        if let Some(literal) = &r.literal {
            if r.live != 0 && quote == literal {
                independent.push(range);
            }
            continue;
        }
        controls.push(range);
        if r.live == 0 {
            retired.push(range);
            continue;
        }
        if let Some(revision) = &r.revision {
            let whole = range == (0, chars.len());
            let sentence = if whole { range } else { clause(&chars, range) };
            let previous = r.previous.as_deref().filter(|s| !s.is_empty() && !whole);
            if let Some(previous) = previous {
                prior.insert(previous);
                replaced
                    .entry(&r.memory)
                    .or_insert_with(|| codes(previous, true));
            }
            if !revision.contains(quote) {
                retired.push(sentence);
                continue;
            }
            if let Some(old) = replaced
                .get_mut(r.memory.as_str())
                .filter(|_| previous.is_some())
            {
                let retained: HashSet<_> =
                    old.intersection(&codes(quote, false)).cloned().collect();
                if !retained.is_empty()
                    && !retained.is_subset(&codes(
                        part(text, r.start.saturating_sub(1), r.end + 1),
                        false,
                    ))
                {
                    // A prefix ending just before the final digit proves nothing.
                    retired.push(sentence);
                    continue;
                }
                old.retain(|id| !retained.contains(id));
            }
            if sentence != range {
                retired.push(sentence);
            }
        }
        verified.push(range);
    }
    let mut repeated = Vec::new();
    if !prior.is_empty() {
        let old: HashSet<_> = replaced.into_values().flatten().collect();
        if !old.is_empty() {
            let mut left = 0;
            for right in stops(&chars).chain(std::iter::once(chars.len())) {
                let fragment: String = chars[left..right].iter().collect();
                if !old.is_disjoint(&codes(&fragment, false)) {
                    repeated.push((left, right));
                }
                left = right;
            }
        }
        for range in independent {
            let quote = part(text, range.0, range.1);
            if !controls.iter().any(|span| overlaps(*span, range))
                && !prior.iter().any(|body| body.contains(quote))
                && codes(quote, false).is_disjoint(&old)
            {
                verified.push(range);
            }
        }
    }
    if retired.is_empty() && repeated.is_empty() {
        return None;
    }
    let mut blocked: Vec<_> = retired.iter().chain(&repeated).copied().collect();
    blocked.sort_unstable();
    let mut result = Vec::new();
    let mut cursor = 0;
    for (start, end) in blocked {
        if start > cursor {
            result.push((cursor, start));
        }
        cursor = cursor.max(end);
    }
    if cursor < chars.len() {
        result.push((cursor, chars.len()));
    }
    // Recover a narrower verified interval only when it lies wholly inside
    // every intersecting retired interval and crosses none of their edges.
    for range in verified {
        let mut hit = false;
        let covered = retired.iter().filter(|r| overlaps(**r, range)).all(|r| {
            hit = true;
            contains(*r, range) && *r != range
        });
        if covered && (hit || repeated.iter().any(|r| overlaps(*r, range))) {
            result.push(range);
        }
    }
    Some(result)
}

pub(crate) fn catalog_supports(text: &str, encoded: &str, range: Option<Interval>) -> bool {
    let Ok(refs) = serde_json::from_str::<Vec<Citation>>(encoded) else {
        return false;
    };
    project(text, &refs)
        .is_none_or(|allowed| range.is_some_and(|s| allowed.into_iter().any(|v| contains(v, s))))
}

pub(crate) fn available(
    scope: &Scope<'_>,
    evidence: &str,
    retiring: &[String],
) -> Result<Option<Vec<Interval>>> {
    available_with_body(scope, evidence, None, retiring)
}

pub(crate) fn available_with_body(
    scope: &Scope<'_>,
    evidence: &str,
    body: Option<&str>,
    retiring: &[String],
) -> Result<Option<Vec<Interval>>> {
    if retiring.is_empty()
        && let Some(cached) = scope.cached_available(evidence)
    {
        return Ok(cached);
    }
    let db = scope.db;
    let mut stmt=db.prepare_cached(&format!("SELECT m.kind,m.slot,m.id,r.start,r.end,prior.body AS previous,
        CASE WHEN m.kind IN ('episode','experience','insight') THEN m.body END AS literal FROM refs r
        JOIN memories m ON m.id=r.memory {}
        WHERE r.evidence=?2 AND m.privacy<=?1 AND (({CONTROLS}) OR ({LITERAL}))",prior_join()))?;
    let mut q = stmt.query((scope.ceiling, evidence))?;
    let mut refs = Vec::new();
    while let Some(row) = q.next()? {
        let key: String = row.get(2)?;
        let literal: Option<String> = row.get(6)?;
        if literal.is_some() && retiring.contains(&key) {
            continue;
        }
        let kind: String = row.get(0)?;
        let head = scope.direct(&kind, &row.get::<_, String>(1)?)?;
        let live = i64::from(head.as_ref().is_some_and(|m| m.id == key));
        let revision = head
            .filter(|row| row.base.is_some() && matches!(kind.as_str(), "fact" | "user"))
            .map(|row| row.body);
        refs.push(Citation {
            start: row.get::<_, u32>(3)? as usize,
            end: row.get::<_, u32>(4)? as usize,
            live,
            revision,
            previous: row.get(5)?,
            literal,
            memory: key,
        });
    }
    let projected = if refs.iter().all(|r| r.literal.is_some()) {
        None
    } else if let Some(text) = body {
        project(text, &refs)
    } else {
        let text: String = db
            .query_row(
                "SELECT body FROM evidence WHERE id=? AND hidden=0 AND privacy<=?",
                (evidence, scope.ceiling),
                |r| r.get(0),
            )
            .optional()?
            .ok_or("invalid_evidence")?;
        project(&text, &refs)
    };
    if retiring.is_empty() {
        scope.store_available(evidence.to_owned(), projected.clone());
    }
    Ok(projected)
}

pub(crate) fn restricted_answer(
    scope: &Scope<'_>,
    evidence: &str,
    retiring: &[String],
) -> Result<bool> {
    let Some(user) = turn_partner(scope.db, evidence, true)? else {
        return Ok(false);
    };
    let hidden=scope.db.prepare_cached(&format!("SELECT e.hidden FROM evidence e JOIN refs r ON e.id=r.evidence
        JOIN memories m ON m.id=r.memory WHERE e.id=? AND e.role='user' AND m.privacy<=? AND {CONTROLS} LIMIT 1"))?
        .query_row(params![user,scope.ceiling],|r|r.get::<_,bool>(0)).optional()?;
    // No alignment between the assistant reply and the user's character offsets.
    Ok(hidden.is_some() && (hidden == Some(true) || available(scope, &user, retiring)?.is_some()))
}

struct RefSource {
    id: String,
    start: usize,
    end: usize,
    meta: Option<(String, String, String)>,
}

pub(crate) fn supported_memory(scope: &Scope<'_>, memory: &str) -> Result<bool> {
    let rows: Vec<RefSource> = {
        let mut stmt = scope.db.prepare_cached(
            "SELECT r.evidence,r.start,r.end,e.role,e.source,e.body FROM refs r
            LEFT JOIN evidence e ON e.id=r.evidence AND e.hidden=0 AND e.privacy<=?2
            WHERE r.memory=?1 ORDER BY r.evidence,r.start,r.end",
        )?;
        stmt.query_map((memory, scope.ceiling), |row| {
            let role: Option<String> = row.get(3)?;
            let source: Option<String> = row.get(4)?;
            let body: Option<String> = row.get(5)?;
            let meta = role.and_then(|r| Some((r, source?, body?)));
            Ok(RefSource {
                id: row.get(0)?,
                start: row.get::<_, u32>(1)? as usize,
                end: row.get::<_, u32>(2)? as usize,
                meta,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for RefSource {
        id,
        start,
        end,
        meta,
    } in rows
    {
        let Some((role, source, body)) = meta else {
            return Ok(false);
        };
        if role == "assistant" && source.starts_with("turn.") && restricted_answer(scope, &id, &[])?
        {
            return Ok(false);
        }
        if available_with_body(scope, &id, Some(&body), &[])?
            .is_some_and(|allowed| !allowed.into_iter().any(|s| contains(s, (start, end))))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn supported(scope: &Scope<'_>, refs: &[Span], retiring: &[String]) -> Result<bool> {
    for r in refs {
        let visible = scope
            .db
            .prepare_cached(
                "SELECT role,source FROM evidence WHERE id=? AND hidden=0 AND privacy<=?",
            )?
            .query_row((&r.id, scope.ceiling), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .optional()?;
        let Some((role, source)) = visible else {
            return Ok(false);
        };
        if role == "assistant"
            && source.starts_with("turn.")
            && restricted_answer(scope, &r.id, retiring)?
        {
            return Ok(false);
        }
        if available(scope, &r.id, retiring)?
            .is_some_and(|allowed| !allowed.into_iter().any(|s| contains(s, (r.start, r.end))))
        {
            return Ok(false);
        }
    }
    Ok(true)
}
