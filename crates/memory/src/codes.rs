//! A code must survive normalization, whole-token checks and outbound
//! filtering. Index terms narrow the search but cannot prove a match.
use crate::{
    redact_for_egress,
    text::{byte_range, code_tokens, masked_spans, part, suffix},
};
use evernook_storage::{
    Result, credential_signal,
    lexical::{normalize, query_expression},
};
use rusqlite::{Connection, functions::FunctionFlags};
use std::collections::HashSet;

pub(crate) type Span = (usize, usize);

#[derive(Clone)]
pub(crate) struct Codes {
    pub all: HashSet<String>,
    pub unindexed: HashSet<String>,
    pub expression: String,
    egress: bool,
}

impl Codes {
    pub fn new(query: &str, egress: bool) -> Result<Self> {
        let query = if egress {
            normalize(&redact_for_egress(query)?)
        } else {
            normalize(query)
        };
        let all: HashSet<_> = code_tokens(&query)
            .into_iter()
            .filter_map(|(word, start)| {
                let labelled = re!(r"(?:编号|单号|号码|编码|\b(?:serial|identifier|code))[\s:#]*$");
                (!suffix(&word) || labelled.is_match(part(&query, 0, start))).then_some(word)
            })
            .collect();
        let mut indexed = all.iter().collect::<Vec<_>>();
        indexed.sort_unstable();
        let expression = indexed
            .iter()
            .take(8)
            .map(|code| {
                let terms = query_expression(code, true);
                format!(
                    "({})",
                    terms
                        .split(" AND ")
                        .take(12)
                        .collect::<Vec<_>>()
                        .join(" AND ")
                )
            })
            .collect::<Vec<_>>()
            .join(" OR ");
        let unindexed = indexed.into_iter().skip(8).cloned().collect();
        Ok(Self {
            all,
            unindexed,
            expression,
            egress,
        })
    }

    pub fn register(&self, db: &Connection) -> Result<()> {
        if !self.all.is_empty() {
            let codes = self.clone();
            let flags = FunctionFlags::SQLITE_UTF8
                | FunctionFlags::SQLITE_DETERMINISTIC
                | FunctionFlags::SQLITE_DIRECTONLY;
            db.create_scalar_function("code_match", 1, flags, move |ctx| {
                let body = ctx.get::<String>(0)?;
                Ok(codes.find(&body, (0, usize::MAX)).is_some())
            })?;
        }
        Ok(())
    }

    pub fn find(&self, body: &str, span: Span) -> Option<Span> {
        self.locate(body, span, true)
            .into_iter()
            .next()
            .map(|(_, span)| span)
    }

    pub fn matched(&self, body: &str, span: Span) -> HashSet<String> {
        self.locate(body, span, false)
            .into_iter()
            .map(|(code, _)| code)
            .collect()
    }

    fn locate(&self, body: &str, (start, end): Span, first: bool) -> Vec<(String, Span)> {
        if self.all.is_empty() {
            return Vec::new();
        }
        let normalized = normalize(body);
        if self.all.len() == 1 && !normalized.contains(self.all.iter().next().unwrap())
            || self.egress && credential_signal(body)
        {
            return Vec::new();
        }
        let masks = if self.egress {
            masked_spans(body)
        } else {
            Vec::new()
        };
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        for (word, offset) in code_tokens(&normalized) {
            if !self.all.contains(&word) || seen.contains(&word) {
                continue;
            }
            let width = word.chars().count();
            let mut lo = offset;
            if !body.is_ascii() && normalize(part(body, 0, lo)) != part(&normalized, 0, offset) {
                lo = original_offset(body, offset);
            }
            let mut hi = lo + width;
            if normalize(part(body, lo, hi)) != word {
                hi = original_offset(body, offset + width);
                if normalize(part(body, lo, hi)) != word {
                    continue;
                }
            }
            hi = hi.min(body.chars().count());
            if lo < start || hi > end {
                continue;
            }
            let bytes = byte_range(body, lo, hi);
            if masks
                .iter()
                .any(|mask| mask.end >= bytes.start && mask.start <= bytes.end)
            {
                continue;
            }
            seen.insert(word.clone());
            found.push((word, (lo, hi)));
            if first || found.len() == self.all.len() {
                break;
            }
        }
        found
    }
}

// A compatibility character may expand to several normalized scalars.
// Recover source offsets only for ambiguous prefixes, then recheck the slice.
fn original_offset(body: &str, normalized: usize) -> usize {
    let mut lo = 0;
    let mut hi = body.chars().count();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if normalize(part(body, 0, mid)).chars().count() < normalized {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}
