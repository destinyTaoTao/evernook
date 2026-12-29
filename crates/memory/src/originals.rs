//! Search originals independently of the derived index. Always retain raw
//! character offsets, even when a disclosure rule covers part of a message.
use crate::{
    citations::{available, restricted_answer},
    codes::{Codes, Span},
    han_bigrams,
    matching::{self, Profiles},
    object_query,
    packet::{Access, add, size},
    prior_codes,
    projection::projection,
    record::{Record, SUMMARIES, ids},
    source_span,
    text::part,
    visibility::Scope,
};
use evernook_storage::{
    Result,
    lexical::{normalize, query_expression, query_grams},
};
use rusqlite::{OptionalExtension, Row};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(crate) mod history;
mod situated;

struct Source {
    id: String,
    role: String,
    entry: String,
    session: String,
    source: String,
    branch: String,
    occurred: String,
    privacy: i64,
    body: String,
}

impl Source {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            role: row.get("role")?,
            entry: row.get("entry")?,
            session: row.get("session")?,
            source: row.get("source")?,
            branch: row.get("branch")?,
            occurred: row.get("occurred")?,
            privacy: row.get("privacy")?,
            body: row.get("body")?,
        })
    }

    fn by_id(scope: &Scope<'_>, id: &str) -> Result<Option<Self>> {
        Ok(scope
            .db
            .prepare_cached(
                "SELECT * FROM evidence WHERE id=?1 AND hidden=0 AND privacy<=?2
            AND id IS NOT ?3",
            )?
            .query_row((id, scope.ceiling, scope.exclude), Self::read)
            .optional()?)
    }

    fn item(&self, pinned: bool) -> Value {
        json!({"id":self.id,"kind":"original","role":self.role,"text":self.body,"entry":self.entry,
              "branch":self.branch,"session":self.session,"occurred_at":self.occurred,
              "pinned":pinned,"privacy":self.privacy})
    }
}

pub(crate) struct Hit {
    source: Source,
    span: Span,
}

impl Hit {
    fn visible(&self) -> &str {
        part(&self.source.body, self.span.0, self.span.1)
    }
}

pub(crate) struct Originals<'a> {
    pub query: &'a str,
    pub codes: &'a Codes,
    pub access: Access,
    pub matched: bool,
    terms: Vec<String>,
    skipped: HashSet<String>,
    profiles: Profiles,
    originals: HashMap<String, String>,
}

impl<'a> Originals<'a> {
    pub fn new(query: &'a str, codes: &'a Codes, access: Access, matched: bool) -> Self {
        Self {
            query,
            codes,
            access,
            matched,
            terms: query_grams(query),
            skipped: HashSet::new(),
            profiles: Profiles::new(),
            originals: HashMap::new(),
        }
    }

    pub fn pins(&self, scope: &Scope<'_>, bundle: &mut Value) -> Result<()> {
        // Start from explicit pins. Walking the recording-time index first
        // can visit every original on an ordinary ledger with few or no pins.
        let mut stmt = scope.db.prepare_cached(
            "SELECT e.* FROM pins p CROSS JOIN evidence e ON p.id=e.id
            WHERE e.hidden=0 AND e.privacy<=?1 AND e.id IS NOT ?2
            ORDER BY e.recorded DESC,e.rowid DESC LIMIT 8",
        )?;
        for row in stmt.query_map((scope.ceiling, scope.exclude), Source::read)? {
            let item = row?.item(true);
            add(
                bundle,
                "evidence",
                item,
                self.access.budget,
                (self.access.budget / 4).min(2048),
                self.access.egress,
                1,
            );
        }
        Ok(())
    }

    fn hit(
        &self,
        scope: &Scope<'_>,
        source: Source,
        prioritize_codes: bool,
    ) -> Result<Option<Hit>> {
        let full = (0, source.body.chars().count());
        if !self.access.egress {
            return Ok(Some(Hit { source, span: full }));
        }
        if source.role == "assistant"
            && source.source.starts_with("turn.")
            && restricted_answer(scope, &source.id, &[])?
        {
            return Ok(None);
        }
        let Some(spans) = available(scope, &source.id, &[])? else {
            return Ok(Some(Hit { source, span: full }));
        };
        let mut best = None;
        let mut score = 0;
        for span in spans {
            let text = normalize(part(&source.body, span.0, span.1));
            let mut hits = if self.terms.is_empty() {
                usize::from(!text.trim().is_empty())
            } else {
                self.terms
                    .iter()
                    .filter(|term| text.contains(*term))
                    .count()
            };
            if prioritize_codes && self.codes.find(&source.body, span).is_some() {
                hits += self.terms.len() + 1;
            }
            if hits > score {
                score = hits;
                best = Some(span);
            }
        }
        Ok(best.map(|span| Hit { source, span }))
    }

    pub fn topic(
        &self,
        scope: &Scope<'_>,
        bundle: &mut Value,
        refs: &[Value],
        seen: &mut HashSet<String>,
    ) -> Result<()> {
        for r in refs {
            let id = r["id"].as_str().ok_or("invalid_evidence")?;
            if seen.insert(id.to_owned())
                && let Some(source) = Source::by_id(scope, id)?
                && let Some(hit) = self.hit(scope, source, false)?
            {
                self.pack(bundle, &hit, self.access.budget, self.access.budget);
            }
        }
        Ok(())
    }

    pub fn candidates(
        &self,
        scope: &Scope<'_>,
        expression: &str,
        blocked: &HashSet<String>,
    ) -> Result<Vec<Hit>> {
        let mut hits = Vec::new();
        let mut seen = HashSet::new();
        for (priority, terms) in [(true, self.codes.expression.as_str()), (false, expression)] {
            if terms.is_empty() {
                continue;
            }
            let filter = if priority {
                "AND code_match(e.body)"
            } else {
                ""
            };
            let sql = format!(
                "SELECT e.id FROM original_search s JOIN evidence e ON e.id=s.id
                WHERE original_search MATCH ?1 AND e.hidden=0 AND e.privacy<=?2 AND e.id IS NOT ?3
                {filter} ORDER BY rank,e.recorded DESC"
            );
            let mut stmt = scope.db.prepare_cached(&sql)?;
            let mut cursor = stmt.query((terms, scope.ceiling, scope.exclude))?;
            while let Some(row) = cursor.next()? {
                let id = row.get::<_, String>(0)?;
                if seen.contains(&id) {
                    continue;
                }
                let Some(source) = Source::by_id(scope, &id)? else {
                    continue;
                };
                let Some(hit) = self.hit(scope, source, true)? else {
                    continue;
                };
                let body = &hit.source.body;
                if priority && self.codes.find(body, hit.span).is_none() {
                    continue;
                }
                if self.matched && hit.source.role == "assistant" {
                    let matched = self.codes.matched(body, hit.span);
                    let Ok(visible) = source_span(body, hit.span.0, hit.span.1, self.access.egress)
                    else {
                        continue;
                    };
                    if !matched.is_disjoint(blocked)
                        || !prior_codes(&normalize(&visible)).is_subset(&matched)
                    {
                        continue;
                    }
                }
                seen.insert(id);
                hits.push(hit);
                if hits.len() == 12 {
                    return Ok(hits);
                }
            }
        }
        Ok(hits)
    }

    // Prefer the occurrence time of the user turn over the insertion time of
    // an imported summary. This is supplemental evidence, never a new fact.
    pub fn newer(&self, scope: &Scope<'_>, records: &[Record]) -> Result<Option<Hit>> {
        if !records
            .iter()
            .any(|row| SUMMARIES.contains(&row.kind.as_str()))
        {
            return Ok(None);
        }
        let query = object_query(self.query);
        let words = re!(r"[\p{L}\p{N}_]+")
            .find_iter(&query)
            .map(|m| m.as_str())
            .collect::<Vec<_>>();
        if words.iter().map(|s| s.chars().count()).sum::<usize>() < 3 {
            return Ok(None);
        }
        let matches = |body: &str, (lo, hi): Span| {
            source_span(body, lo, hi, self.access.egress).is_ok_and(|visible| {
                let normalized = normalize(&visible);
                words.iter().all(|w| normalized.contains(w))
            })
        };
        let anchors = records
            .iter()
            .filter(|m| matches(&m.body, (0, m.body.chars().count())))
            .map(|m| &m.id)
            .collect::<Vec<_>>();
        let latest: String = scope.db.query_row(
            "SELECT coalesce(max(e.occurred),'') FROM refs r
            JOIN evidence e ON e.id=r.evidence WHERE r.memory IN (SELECT value FROM json_each(?))",
            [serde_json::to_string(&anchors)?],
            |r| r.get(0),
        )?;
        let terms = query_expression(&query, true);
        if terms.is_empty() {
            return Ok(None);
        }
        // Count one beyond the output window. Only materialize a complete,
        // small set of eligible turns, never a prefix before the FTS match.
        const WINDOW: i64 = 12;
        const PROBE: i64 = WINDOW + 1;
        const ELIGIBLE: &str = "e.hidden=0 AND e.privacy<=?1 AND e.id IS NOT ?2
            AND e.role='user' AND e.entry<>'@notes' AND e.occurred>?3";
        let count: i64 = scope.db.query_row(
            &format!(
                "SELECT count(*) FROM (SELECT 1 FROM evidence e WHERE {ELIGIBLE} LIMIT {PROBE})"
            ),
            (scope.ceiling, scope.exclude, &latest),
            |row| row.get(0),
        )?;
        let search = match count {
            0 => return Ok(None),
            1..=WINDOW => format!(
                "WITH recent AS MATERIALIZED (
                 SELECT e.id,e.occurred,e.recorded,e.rowid AS rowid FROM evidence e WHERE {ELIGIBLE})
                 SELECT e.id FROM original_search s JOIN recent e ON e.id=s.id
                 WHERE original_search MATCH ?4"
            ),
            _ => format!(
                "SELECT e.id FROM original_search s JOIN evidence e ON e.id=s.id
                 WHERE original_search MATCH ?4 AND {ELIGIBLE}"
            ),
        };
        let keys = ids(
            scope.db,
            &format!(
                "{search} ORDER BY e.occurred DESC,e.recorded DESC,e.rowid DESC LIMIT {WINDOW}"
            ),
            (scope.ceiling, scope.exclude, latest, terms),
        )?;
        for key in keys {
            if let Some(source) = Source::by_id(scope, &key)?
                && let Some(hit) = self.hit(scope, source, false)?
                && matches(&hit.source.body, hit.span)
            {
                return Ok(Some(hit));
            }
        }
        Ok(None)
    }

    pub fn profiles(&mut self, bundle: &Value, skipped: HashSet<String>) {
        if !self.matched {
            return;
        }
        self.skipped = skipped;
        for item in bundle["user"].as_array().unwrap() {
            for r in item["sources"].as_array().unwrap() {
                self.profiles
                    .entry(r["id"].as_str().unwrap().to_owned())
                    .or_default()
                    .insert(item["text"].as_str().unwrap().to_owned());
            }
        }
    }

    fn packed<'b>(&'b self, bundle: &'b Value) -> Vec<(&'b str, (&'b str, &'b str))> {
        bundle["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["pinned"] != true)
            .filter_map(|item| {
                let id = item["id"].as_str()?;
                Some((
                    id,
                    (self.originals.get(id)?.as_str(), item["text"].as_str()?),
                ))
            })
            .collect()
    }

    pub fn add(
        &mut self,
        bundle: &mut Value,
        hits: &[Hit],
        priority: bool,
        total: usize,
        limit: usize,
    ) {
        let mut seen: HashSet<_> = bundle["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["id"].as_str().map(String::from))
            .collect();
        for hit in hits {
            if priority
                && !self.codes.all.is_empty()
                && self.codes.find(&hit.source.body, hit.span).is_none()
            {
                continue;
            }
            if self.matched {
                self.originals
                    .insert(hit.source.id.clone(), hit.visible().to_owned());
            }
            if !seen.insert(hit.source.id.clone()) {
                continue;
            }
            if self.skipped.contains(&hit.source.id) {
                let body = normalize(hit.visible());
                let literal = self
                    .terms
                    .iter()
                    .any(|term| term.is_ascii() && body.contains(term));
                if !literal
                    && han_bigrams(self.query, false)
                        .intersection(&han_bigrams(&body, false))
                        .count()
                        < 2
                {
                    continue;
                }
            }
            self.pack(bundle, hit, total, limit);
        }
        if self.matched {
            let packed = self.packed(bundle);
            let texts = packed.iter().map(|(_, text)| *text).collect::<Vec<_>>();
            let weak = matching::weak_originals(self.query, &texts);
            let rejected = weak
                .into_iter()
                .map(|i| packed[i].0)
                .filter(|id| !self.profiles.contains_key(*id))
                .map(String::from)
                .collect();
            omit(bundle, &rejected);
        }
    }

    pub fn filter(&self, scope: &Scope<'_>, bundle: &mut Value) -> Result<()> {
        if !self.matched {
            return Ok(());
        }
        if !self.profiles.is_empty() && !self.originals.is_empty() {
            let texts = self
                .packed(bundle)
                .into_iter()
                .map(|(id, text)| (id.to_owned(), text))
                .collect();
            let mut weak = matching::weak_profile_sources(self.query, &texts, &self.profiles);
            for layer in ["soul", "active", "care", "memories"] {
                for row in bundle[layer].as_array().unwrap() {
                    for source in row["sources"].as_array().unwrap() {
                        weak.remove(source["id"].as_str().unwrap());
                    }
                }
            }
            if !weak.is_empty() {
                let sql = format!(
                    "{} SELECT DISTINCT r.evidence FROM refs r JOIN visible m ON m.id=r.memory
                    WHERE m.kind='user' AND r.evidence IN (SELECT value FROM json_each(?4))",
                    projection(scope.db)?
                );
                let rejected = ids(
                    scope.db,
                    &sql,
                    (
                        scope.ceiling,
                        scope.at,
                        scope.exclude,
                        serde_json::to_string(&weak)?,
                    ),
                )?;
                omit(bundle, &rejected.into_iter().collect());
            }
        }
        if self.codes.all.is_empty() {
            let items = |data: &Value| {
                data["memories"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .chain(data["evidence"].as_array().unwrap())
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let highlights = items(bundle);
            let shown = highlights
                .iter()
                .map(|item| {
                    let text = item["text"].as_str().unwrap();
                    (text, text)
                })
                .collect::<Vec<_>>();
            let weak = matching::weak_originals(self.query, &shown);
            let mut i = 0;
            bundle["memories"].as_array_mut().unwrap().retain(|item| {
                let keep =
                    !weak.contains(&i) || !SUMMARIES.contains(&item["kind"].as_str().unwrap());
                i += 1;
                keep
            });
            let highlights = items(bundle);
            let texts = highlights
                .iter()
                .map(|item| {
                    let text = item["text"].as_str().unwrap();
                    (
                        self.originals
                            .get(item["id"].as_str().unwrap())
                            .map(String::as_str)
                            .unwrap_or(text),
                        text,
                    )
                })
                .collect::<Vec<_>>();
            let rivals = matching::rivals(self.query, &texts);
            let rejected = rivals
                .into_iter()
                .map(|i| &highlights[i])
                .filter(|item| {
                    item["kind"] != "original"
                        || (item["pinned"] != true
                            && !self.profiles.contains_key(item["id"].as_str().unwrap()))
                })
                .map(|item| item["id"].as_str().unwrap().to_owned())
                .collect::<HashSet<_>>();
            bundle["memories"]
                .as_array_mut()
                .unwrap()
                .retain(|item| !rejected.contains(item["id"].as_str().unwrap()));
            omit(bundle, &rejected);
        }
        Ok(())
    }

    fn pack(&self, bundle: &mut Value, hit: &Hit, total: usize, limit: usize) {
        let remote = self.access.egress;
        let mut item = hit.source.item(false);
        let body = &hit.source.body;
        let body_len = body.chars().count();
        let (lo, hi) = hit.span;
        if lo > 0 || hi != body_len {
            let Ok(quote) = source_span(body, lo, hi, remote) else {
                return;
            };
            item["text"] = json!(quote);
            item["excerpt"] = json!(true);
            item["start"] = json!(lo);
            item["end"] = json!(hi);
        }
        if add(bundle, "evidence", item, total, limit, remote, 1) {
            return;
        }
        if limit < total && size(&json!(hit.visible())) < total {
            return;
        }
        // Keep enough room for metadata and JSON escaping. The final add
        // checks the actual serialized bundle after outbound redaction.
        let mut item = hit.source.item(false);
        item["text"] = json!("");
        item["excerpt"] = json!(true);
        item["start"] = json!(0);
        item["end"] = json!(body_len);
        let remaining = total
            .saturating_sub(size(bundle))
            .min(limit.saturating_sub(size(&bundle["evidence"])));
        let width = (remaining.saturating_sub(size(&item) + 8) / 4).min(240);
        if width < 24 {
            return;
        }
        let (start, end) = if let Some((a, b)) = self.codes.find(body, hit.span) {
            if b - a > width {
                return;
            }
            let start = ((a + b).saturating_sub(width) / 2)
                .min(hi.saturating_sub(width))
                .max(lo);
            (start, hi.min(start + width))
        } else {
            let Some((a, b)) = excerpt_bounds(hit.visible(), &self.terms, width) else {
                return;
            };
            (lo + a, lo + b)
        };
        let Ok(text) = source_span(body, start, end, remote) else {
            return;
        };
        item["text"] = json!(text);
        item["start"] = json!(start);
        item["end"] = json!(end);
        add(bundle, "evidence", item, total, limit, remote, 1);
    }
}

fn omit(bundle: &mut Value, rejected: &HashSet<String>) {
    if !rejected.is_empty() {
        bundle["evidence"]
            .as_array_mut()
            .unwrap()
            .retain(|item| !rejected.contains(item["id"].as_str().unwrap()));
    }
}

fn excerpt_bounds(text: &str, terms: &[String], width: usize) -> Option<Span> {
    if terms.is_empty() {
        return None;
    }
    let mut offsets = text.char_indices().map(|(i, _)| i).collect::<Vec<_>>();
    let len = offsets.len();
    if len <= width {
        return None;
    }
    offsets.push(text.len());
    let mut best = (0, 0);
    let mut selected = None;
    for end in (width..len + width / 2).step_by(width / 2) {
        let end = end.min(len);
        let start = end - width;
        let window = normalize(&text[offsets[start]..offsets[end]]);
        let n = window.chars().count();
        let middle = part(&window, n / 4, n - n / 4);
        let mut score = (0, 0);
        for term in terms {
            if window.contains(term) {
                score.0 += 1;
                if middle.contains(term) {
                    score.1 += 1;
                }
            }
        }
        if score > best {
            best = score;
            selected = Some((start, end));
        }
        if end == len {
            break;
        }
    }
    selected
}
