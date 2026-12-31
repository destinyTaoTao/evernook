//! Convert untrusted JSON into ledger draft fields. Every quoted span is
//! reconstructed from the actual page, including its full-text character offset.
use crate::{
    SOURCE_WINDOW, calendar,
    clues::code_subject,
    page::{Page, Source},
    runs::{draft_error, tier_name},
};
use evernook_memory::{TOPICS, conflicting_code_subject, draft_codes, quoted_codes, source_span};
use evernook_storage::{Result, bounded_text, identifier, lexical::normalize};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    sync::LazyLock,
};

pub type Counts = BTreeMap<String, usize>;
const BAD: &str = "invalid_draft";
const QUOTE: &str = "invalid_evidence";
const MERGE: &str = "invalid_merge";
const VERSION: &str = "invalid_fact_dependency";

pub fn key(prefix: &str, parts: &[&str]) -> String {
    let bytes = serde_json::to_vec(parts).expect("strings are JSON values");
    let digest = format!("{:x}", Sha256::digest(bytes));
    format!("{prefix}:{}", &digest[..40])
}

fn normalized(text: &str) -> (String, Vec<usize>) {
    static PUNCTUATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{P}").unwrap());
    let mut normalized = String::new();
    let mut offsets = Vec::new();
    for (idx, c) in text.chars().enumerate() {
        for piece in normalize(&c.to_string()).chars() {
            if !piece.is_whitespace() && !PUNCTUATION.is_match(piece.encode_utf8(&mut [0u8; 4])) {
                normalized.push(piece);
                offsets.push(idx);
            }
        }
    }
    (normalized, offsets)
}

pub(crate) fn normalized_text(text: &str) -> String {
    // Quotation matching tolerates missing punctuation. Fact equality cannot:
    // a decimal point, sign, slash or unit separator can change the value.
    // Only ignore a final full stop and spacing around Han characters.
    let text = normalize(text);
    let mut result = String::new();
    let mut space = false;
    let han = |c| matches!(c, '\u{3400}'..='\u{9fff}');
    for c in text.trim().trim_end_matches(['。', '.']).chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !han(c) && result.chars().next_back().is_some_and(|p| !han(p)) {
            result.push(' ');
        }
        result.push(c);
        space = false;
    }
    result
}

fn unique_index(text: &str, needle: &str) -> Option<usize> {
    let first = text.find(needle)?;
    let next = first + text[first..].chars().next()?.len_utf8();
    (!text[next..].contains(needle)).then(|| text[..first].chars().count())
}

fn quote_bounds(original: &str, quote: &str, preview: &str) -> Result<(usize, usize)> {
    if quote.trim().is_empty() || quote.contains("[redacted]") {
        return Err(QUOTE.into());
    }
    if let Some(start) = unique_index(original, quote)
        && preview.contains(quote)
    {
        return Ok((start, start + quote.chars().count()));
    }
    let wanted = normalized(quote).0;
    let count = wanted.chars().count();
    if count < 4 || unique_index(&normalized(preview).0, &wanted).is_none() {
        return Err(QUOTE.into());
    }
    let (text, offsets) = normalized(original);
    let start = unique_index(&text, &wanted).ok_or(QUOTE)?;
    Ok((offsets[start], offsets[start + count - 1] + 1))
}

struct Citation<'a> {
    source: &'a Source,
    start: usize,
    end: usize,
    quote: String,
}

impl<'a> Citation<'a> {
    fn checked(page: &'a Page, input: &Value, remote: bool) -> Result<Self> {
        let source = page
            .sources
            .iter()
            .find(|s| input["id"] == s.id)
            .ok_or(BAD)?;
        let quote = input["quote"].as_str().ok_or(BAD)?;
        bounded_text(quote, 4096, false)?;
        let original = source
            .text
            .chars()
            .skip(source.offset)
            .take(SOURCE_WINDOW)
            .collect::<String>();
        let (left, right) = quote_bounds(&original, quote, &source.preview(remote)?)?;
        let start = left + source.offset;
        let end = right + source.offset;
        let quote = original
            .chars()
            .skip(left)
            .take(right - left)
            .collect::<String>();
        if remote && source_span(&source.text, start, end, true)? != quote {
            return Err(QUOTE.into());
        }
        Ok(Self {
            source,
            start,
            end,
            quote,
        })
    }
    fn paired_user(
        &self,
        page: &'a Page,
        body: &str,
        missing: &HashSet<String>,
        remote: bool,
    ) -> Option<Self> {
        if missing.len() != 1 || self.source.role != "assistant" {
            return None;
        }
        let paired = page.pairs.get(&self.source.id)?;
        let user = page
            .sources
            .iter()
            .find(|source| source.id == *paired && source.role == "user")?;
        let end = user.text.chars().count();
        if user.offset != 0 || end > SOURCE_WINDOW || user.preview(remote).ok()? != user.text {
            return None;
        }
        let subject = code_subject(&user.text)?;
        if !normalize(body).contains(&subject)
            || !normalize(&self.quote).contains(&subject)
            || draft_codes(&user.text) != *missing
            || quoted_codes(&self.source.text, self.start, self.end) != *missing
        {
            return None;
        }
        Some(Self {
            source: user,
            start: 0,
            end,
            quote: user.text.clone(),
        })
    }
    fn value(&self) -> Value {
        json!({"id":self.source.id,"start":self.start,"end":self.end,"quote":self.quote})
    }
}

/// Verify a raw citation span against a prepared page with the exact same
/// Unicode-offset and remote-redaction rules used for ordinary drafts.
pub(crate) fn verified_citation<'a>(
    page: &'a Page,
    input: &Value,
    remote: bool,
) -> Result<(&'a Source, usize, usize, Value)> {
    let citation = Citation::checked(page, input, remote)?;
    Ok((
        citation.source,
        citation.start,
        citation.end,
        citation.value(),
    ))
}

fn merge_of(item: &Value, page: &Page, daily: bool, kind: &str) -> Result<Option<Value>> {
    let Some(raw) = item.get("merge_of") else {
        return Ok(None);
    };
    let parents = raw
        .as_array()
        .filter(|p| (2..=8).contains(&p.len()))
        .ok_or(MERGE)?;
    let mut unique = HashSet::new();
    let subject = item["merge_subject"].as_str().ok_or(MERGE)?;
    if !daily
        || kind != "insight"
        || !item["valid_at"].is_null()
        || !item["expires_at"].is_null()
        || parents.iter().any(|id| {
            !id.is_string() || !page.history.iter().any(|h| h["id"] == *id) || !unique.insert(id)
        })
    {
        return Err(MERGE.into());
    }
    Ok(Some(json!({"parents":parents,"subject":subject})))
}

pub fn revision(draft: &Value) -> bool {
    draft["kind"] == "fact"
        && matches!(
            draft["action"].as_str(),
            Some("correct" | "change" | "dispute" | "retract")
        )
}

fn checked(
    item: &Value,
    page: &Page,
    job: &str,
    privacy: i64,
    remote: bool,
    used: &mut HashSet<(String, String)>,
) -> Result<Value> {
    let daily = job.starts_with("dream:");
    let kind = item["kind"].as_str().ok_or(BAD)?;
    let allowed = if daily {
        matches!(
            kind,
            "insight" | "care" | "experience" | "soul" | "user" | "fact"
        )
    } else {
        matches!(kind, "episode" | "active" | "fact" | "user")
    };
    if !allowed {
        return Err(BAD.into());
    }
    if !item["topic"].is_null() && !item["topic"].as_str().is_some_and(|s| TOPICS.contains(&s)) {
        return Err("invalid_topic".into());
    }
    let merge = merge_of(item, page, daily, kind)?;
    let slot = item["slot"].as_str().ok_or(BAD)?;
    identifier(slot)?;
    let slot = match kind {
        "episode" => key(
            "session",
            &[
                job,
                &privacy.to_string(),
                &page.sources.first().ok_or(QUOTE)?.page_key(),
            ],
        ),
        "active" | "care" | "insight" => format!("{}:{slot}", tier_name(privacy)),
        "soul" | "user" | "fact" if slot == "owner" => return Err(BAD.into()),
        _ => slot.to_string(),
    };
    let unique = (kind.to_string(), slot.clone());
    if used.contains(&unique) {
        return Err("duplicate_slot".into());
    }
    let citations = item["sources"]
        .as_array()
        .filter(|s| (1..=12).contains(&s.len()))
        .ok_or(QUOTE)?;
    let mut refs = citations
        .iter()
        .map(|input| Citation::checked(page, input, remote))
        .collect::<Result<Vec<_>>>()?;
    let action = item
        .get("action")
        .map_or(Some("assert"), Value::as_str)
        .ok_or(BAD)?;
    let target = &item["target"];
    let mut body = item["text"].as_str().ok_or(BAD)?.to_owned();
    bounded_text(&body, 4096, false)?;
    if revision(item) {
        let mut statements = vec![body.as_str()];
        statements.extend(refs.iter().map(|r| r.quote.as_str()));
        let valid = page.facts.iter().any(|head| {
            head["id"] == *target
                && (head["revisable"] == 1 || head["revisable"] == true)
                && if head["action"] == "dispute" {
                    matches!(action, "change" | "correct")
                } else {
                    !conflicting_code_subject(
                        head["body"].as_str().unwrap_or_default(),
                        &statements,
                    )
                }
        });
        if !valid {
            return Err("fact_revision_conflict".into());
        }
    }
    let mut versions = match item.get("fact_versions") {
        None => vec![],
        Some(v) => v
            .as_array()
            .filter(|vs| vs.len() <= 12)
            .ok_or(VERSION)?
            .clone(),
    };
    if revision(item) && versions.len() == 1 && versions[0] == *target {
        versions.clear();
    }
    if versions.iter().any(|id| {
        !id.is_string()
            || !page
                .facts
                .iter()
                .any(|h| h["id"] == *id && h["action"] != "dispute")
    }) {
        return Err(VERSION.into());
    }
    let mut missing = draft_codes(&body);
    if !missing.is_empty() {
        for citation in &refs {
            if citation.source.role == "user" {
                for code in quoted_codes(&citation.source.text, citation.start, citation.end) {
                    missing.remove(&code);
                }
            }
        }
        if !missing.is_empty() {
            let echo =
                if matches!(kind, "episode" | "insight") && refs.len() == 1 && merge.is_none() {
                    refs[0].paired_user(page, &body, &missing, remote)
                } else {
                    None
                };
            refs.push(echo.ok_or("unsupported_identifier")?);
        }
    }
    if daily && matches!(kind, "insight" | "experience") {
        body = calendar::anchor(
            &body,
            refs.iter()
                .map(|c| (c.quote.as_str(), c.source.local_at.as_str())),
        )?;
    }
    if kind == "user" {
        body = body.trim().into();
    }
    // Whitelist the materialized fields. Model-supplied IDs, authority,
    // privacy, approval and basis are never forwarded to the ledger.
    let mut draft = json!({"kind":kind,"slot":slot,"text":body,"action":action,
        "refs":refs.iter().map(Citation::value).collect::<Vec<_>>(),"fact_versions":versions,
        "review_required":matches!(kind,"active"|"care")&&!page.facts.is_empty()&&item.get("fact_versions").is_none(),
        "privacy":privacy,"materialize":true,"basis":page.basis});
    for field in ["target", "valid_at", "expires_at", "topic"] {
        if !item[field].is_null() {
            draft[field] = item[field].clone();
        }
    }
    if let Some(merge) = merge {
        draft["merge"] = merge;
    }
    used.insert(unique);
    Ok(draft)
}

pub fn convert(
    page: &Page,
    job: &str,
    privacy: i64,
    remote: bool,
    output: Vec<Value>,
    rejected: &mut Counts,
) -> Vec<Value> {
    let mut used = HashSet::new();
    let mut result = Vec::new();
    for item in output {
        match checked(&item, page, job, privacy, remote, &mut used) {
            Ok(draft) => result.push(draft),
            Err(e) => *rejected.entry(draft_error(&e.0).into()).or_default() += 1,
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quote_positions_are_unicode_characters_and_require_a_unique_visible_match() -> Result<()> {
        let original = "🌿明天去，木桥见ＡＢ。";
        assert_eq!(quote_bounds(original, "木桥见ＡＢ", original)?, (5, 10));
        assert_eq!(quote_bounds(original, "明天去木桥见ab", original)?, (1, 10));
        assert!(quote_bounds("木桥见明天木桥见明天", "木桥见明天", "木桥见明天").is_err());
        assert!(quote_bounds("木桥见明天", "木桥见明天", "[redacted]").is_err());
        assert!(quote_bounds("甲甲甲", "甲甲", "甲甲甲").is_err());
        Ok(())
    }

    fn src(role: &str, id: &str, text: &str) -> Source {
        Source {
            id: id.into(),
            role: role.into(),
            text: text.into(),
            local_at: String::new(),
            privacy: 0,
            offset: 0,
        }
    }

    #[test]
    fn echo_requires_exact_captured_pair_standalone_subject_and_code() {
        let mut page = Page {
            sources: vec![
                src("user", "u", "木盒编号是 AB-241。"),
                src("assistant", "a", "木盒编号是 AB-241。"),
            ],
            ..Page::default()
        };
        let draft = json!({"kind":"episode","text":"木盒编号是 AB-241。","slot":"item","sources":[{"id":"a","quote":"木盒编号是 AB-241。"}]});
        let mut reasons = Counts::new();
        assert!(
            convert(
                &page,
                "micro:test",
                0,
                false,
                vec![draft.clone()],
                &mut reasons
            )
            .is_empty()
        );
        page.pairs.insert("a".into(), "u".into());
        let result = convert(
            &page,
            "micro:test",
            0,
            false,
            vec![draft.clone()],
            &mut reasons,
        );
        assert_eq!(result[0]["refs"][1]["id"], "u");
        page.sources[0].text = "木盒编号可能是 AB-241。".into();
        assert!(convert(&page, "micro:test", 0, false, vec![draft], &mut reasons).is_empty());
        assert_eq!(reasons.get("unsupported_identifier"), Some(&2));
    }
}
