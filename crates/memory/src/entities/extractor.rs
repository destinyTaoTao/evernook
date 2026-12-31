//! Deterministic zero-model entity and relation extractor.
//! Recognizes alphanumeric codes, `@handles`, quoted names, Chinese
//! `对象的属性` patterns, and capitalized proper names/acronyms, returning
//! exact Unicode scalar `[start, end)` spans relative to `body`.
use super::{ExtractedEdge, ExtractedEntity, Extraction};
use crate::text::{is_han, masked_spans, object_query, prior_codes};
use evernook_storage::lexical::normalize;
use std::collections::HashSet;
use std::ops::Range;

const MAX_ENTITIES_PER_MEMORY: usize = 24;
const MAX_COOCCUR_EDGES: usize = 6;

const STOP_PROPER: &[&str] = &[
    "the",
    "and",
    "for",
    "not",
    "but",
    "with",
    "from",
    "this",
    "that",
    "have",
    "will",
    "into",
    "utc",
    "gmt",
    "http",
    "https",
    "url",
    "json",
    "true",
    "false",
    "null",
    "none",
    "user",
    "assistant",
    "system",
    "local",
];

fn byte_to_char_offset(text: &str, byte_pos: usize) -> usize {
    let prefix = &text[..byte_pos];
    if prefix.is_ascii() {
        byte_pos
    } else {
        prefix.chars().count()
    }
}

/// Fast O(N) byte pre-check that returns `false` only when [`masked_spans`] is
/// guaranteed to return empty (no `@`, no `:`, and no >=9-byte phone/date run
/// containing at least 2 ASCII digits).
fn may_have_masked_span(body: &str) -> bool {
    let mut run = 0usize;
    let mut digits = 0usize;
    for b in body.bytes() {
        if b == b'@' || b == b':' {
            return true;
        }
        if b.is_ascii_digit() || matches!(b, b'(' | b')' | b' ' | b'-') {
            run += 1;
            if b.is_ascii_digit() {
                digits += 1;
            }
            if run >= 9 && digits >= 2 {
                return true;
            }
        } else {
            run = 0;
            digits = 0;
        }
    }
    false
}

fn may_have_alnum_code(body: &str) -> bool {
    let mut has_digit = false;
    let mut has_letter = false;
    for c in body.chars() {
        if c.is_ascii_digit() || ('０'..='９').contains(&c) {
            has_digit = true;
        } else if c.is_ascii_alphabetic()
            || ('Ａ'..='Ｚ').contains(&c)
            || ('ａ'..='ｚ').contains(&c)
        {
            has_letter = true;
        }
        if has_digit && has_letter {
            return true;
        }
    }
    false
}

fn canonicalize(raw: &str) -> String {
    normalize(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn overlaps_mask(byte_range: &Range<usize>, masks: &[Range<usize>]) -> bool {
    masks
        .iter()
        .any(|m| m.start < byte_range.end && m.end > byte_range.start)
}

struct EntityCollector {
    out: Vec<ExtractedEntity>,
    seen: HashSet<(String, String, usize, usize)>,
}

impl EntityCollector {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            seen: HashSet::new(),
        }
    }

    fn overlaps(&self, span: &Range<usize>) -> bool {
        self.out
            .iter()
            .any(|e| e.start < span.end && e.end > span.start)
    }

    fn push(
        &mut self,
        canonical: String,
        surface: String,
        kind: &str,
        span: Range<usize>,
        mut aliases: Vec<String>,
    ) {
        if self.out.len() >= MAX_ENTITIES_PER_MEMORY
            || canonical.is_empty()
            || canonical.chars().count() > 64
            || span.start >= span.end
        {
            return;
        }
        let key = (canonical.clone(), kind.to_owned(), span.start, span.end);
        if !self.seen.insert(key) {
            return;
        }
        let norm_surface = canonicalize(&surface);
        if !norm_surface.is_empty() && norm_surface != canonical {
            aliases.push(norm_surface);
        }
        let trimmed = surface.trim().to_owned();
        if !trimmed.is_empty() && trimmed != canonical && !aliases.contains(&trimmed) {
            aliases.push(trimmed);
        }
        aliases.sort();
        aliases.dedup();
        self.out.push(ExtractedEntity {
            canonical,
            surface: surface.trim().to_owned(),
            kind: kind.to_owned(),
            start: span.start,
            end: span.end,
            aliases,
        });
    }
}

/// Extract deterministic entities and relations from a memory body.
pub(crate) fn extract_deterministic(body: &str) -> Extraction {
    if body.trim().is_empty() {
        return Extraction::default();
    }
    let masks = if may_have_masked_span(body) {
        masked_spans(body)
    } else {
        Vec::new()
    };
    let mut collector = EntityCollector::new();
    let mut edges: Vec<ExtractedEdge> = Vec::new();
    let mut seen_edges: HashSet<(String, String, String)> = HashSet::new();

    // 1. Alphanumeric codes (reusing prior_codes rules to exclude units/scientific notation).
    let valid_codes = if may_have_alnum_code(body) {
        prior_codes(&normalize(body))
    } else {
        HashSet::new()
    };
    if !valid_codes.is_empty() {
        for m in
            re!(r"[A-Za-z0-9Ａ-Ｚａ-ｚ０-９][A-Za-z0-9Ａ-Ｚａ-ｚ０-９_‐－-]{1,31}").find_iter(body)
        {
            if overlaps_mask(&m.range(), &masks) {
                continue;
            }
            let surface = m.as_str();
            let canon = normalize(surface).replace('‐', "-");
            if !valid_codes.contains(&canon) {
                continue;
            }
            let start = byte_to_char_offset(body, m.start());
            let end = start + surface.chars().count();
            collector.push(canon, surface.to_owned(), "code", start..end, Vec::new());
        }
    }

    // 2. @handles (must not be preceded by alphanumeric/dot/underscore so emails are excluded).
    if body.contains('@') {
        for cap in re!(
            r"(?:^|[\s,，。：:(\[（])(?P<handle>@[A-Za-z][A-Za-z0-9_.-]{1,31})(?:$|[^A-Za-z0-9_.-])"
        )
        .captures_iter(body)
        {
            let Some(m) = cap.name("handle") else {
                continue;
            };
            if overlaps_mask(&m.range(), &masks) {
                continue;
            }
            let surface = m.as_str();
            let canon = canonicalize(surface);
            let bare = canon.trim_start_matches('@').to_owned();
            let start = byte_to_char_offset(body, m.start());
            let end = start + surface.chars().count();
            let aliases = if bare.len() >= 2 {
                vec![bare]
            } else {
                Vec::new()
            };
            collector.push(canon, surface.to_owned(), "handle", start..end, aliases);
        }
    }

    // 3. Quoted names: 《...》, 「...」, 『...』, “...”, "...".
    if body.contains(['《', '「', '『', '“', '"']) {
        for cap in re!(
            r#"(?:《(?P<q1>[^《》\r\n]{2,32})》|「(?P<q2>[^「」\r\n]{2,32})」|『(?P<q3>[^『』\r\n]{2,32})』|“(?P<q4>[^“”\r\n]{2,32})”|"(?P<q5>[^"\r\n]{2,32})")"#
        )
        .captures_iter(body)
        {
            let Some(m) = cap
                .name("q1")
                .or_else(|| cap.name("q2"))
                .or_else(|| cap.name("q3"))
                .or_else(|| cap.name("q4"))
                .or_else(|| cap.name("q5"))
            else {
                continue;
            };
            if overlaps_mask(&m.range(), &masks) {
                continue;
            }
            let surface = m.as_str().trim();
            if surface.chars().count() < 2
                || !surface.chars().any(char::is_alphabetic)
                || surface.contains("://")
                || surface.contains('@')
            {
                continue;
            }
            let canon = canonicalize(surface);
            let start = byte_to_char_offset(body, m.start());
            let end = start + m.as_str().chars().count();
            collector.push(canon, surface.to_owned(), "quoted", start..end, Vec::new());
        }
    }

    // 4. Chinese `对象的属性` patterns (copula + value -> explicit semantic edge,
    // plus bare `对象的属性` fallback for entity-subject recognition).
    if body.contains('的') {
        let demonstrative = re!(
            r"^(?:这|那|该|本次|同一|上述|刚才|我们|大家|咱们|今天|今日|明天|昨天|当前|目前|最新|原有|原本)"
        );
        for cap in re!(
            r"(?P<subj>[\p{Han}]{2,14})的(?P<attr>[\p{Han}&&[^是为在改换定]]{2,8})(?:现在|目前|原定)?(?:是|为|在|改为|改到|改在|换到|定在)\s*(?P<val>[^，,。！？!?；;\r\n]{1,32})"
        )
        .captures_iter(body)
        {
            let (Some(sm), Some(am), Some(vm)) =
                (cap.name("subj"), cap.name("attr"), cap.name("val"))
            else {
                continue;
            };
            if overlaps_mask(&sm.range(), &masks) {
                continue;
            }
            let subj = sm.as_str();
            let attr = am.as_str();
            if demonstrative.is_match(subj) || demonstrative.is_match(attr) {
                continue;
            }
            let subj_canon = canonicalize(subj);
            let subj_start = byte_to_char_offset(body, sm.start());
            let subj_end = subj_start + subj.chars().count();
            collector.push(
                subj_canon.clone(),
                subj.to_owned(),
                "subject",
                subj_start..subj_end,
                Vec::new(),
            );

            let raw_val = vm.as_str().trim();
            if raw_val.is_empty() || overlaps_mask(&vm.range(), &masks) {
                continue;
            }
            let pred = canonicalize(attr);
            let val_codes = prior_codes(&normalize(raw_val));
            if !val_codes.is_empty() {
                for code in val_codes {
                    if seen_edges.insert((subj_canon.clone(), pred.clone(), code.clone())) {
                        edges.push(ExtractedEdge {
                            src_canonical: subj_canon.clone(),
                            src_kind: "subject".to_owned(),
                            predicate: pred.clone(),
                            dst_canonical: code,
                            dst_kind: "code".to_owned(),
                        });
                    }
                }
            } else {
                let cleaned = raw_val
                    .trim_matches(|c: char| "。！？!?.,，；;：:\"'「」《》".contains(c))
                    .trim();
                let count = cleaned.chars().count();
                if (2..=18).contains(&count)
                    && !cleaned.contains("://")
                    && !cleaned.contains('@')
                    && cleaned.chars().any(char::is_alphabetic)
                {
                    let val_canon = canonicalize(cleaned);
                    if val_canon != subj_canon {
                        let v_start = byte_to_char_offset(body, vm.start());
                        let v_end = v_start + cleaned.chars().count();
                        collector.push(
                            val_canon.clone(),
                            cleaned.to_owned(),
                            "subject",
                            v_start..v_end,
                            Vec::new(),
                        );
                        if seen_edges.insert((subj_canon.clone(), pred.clone(), val_canon.clone()))
                        {
                            edges.push(ExtractedEdge {
                                src_canonical: subj_canon.clone(),
                                src_kind: "subject".to_owned(),
                                predicate: pred,
                                dst_canonical: val_canon,
                                dst_kind: "subject".to_owned(),
                            });
                        }
                    }
                }
            }
        }
        for cap in re!(r"(?P<subj>[\p{Han}]{2,14})的(?P<attr>[\p{Han}&&[^是为在]]{2,8})")
            .captures_iter(body)
        {
            let (Some(sm), Some(am)) = (cap.name("subj"), cap.name("attr")) else {
                continue;
            };
            if overlaps_mask(&sm.range(), &masks) {
                continue;
            }
            let subj = sm.as_str();
            let attr = am.as_str();
            if demonstrative.is_match(subj) || demonstrative.is_match(attr) {
                continue;
            }
            let subj_canon = canonicalize(subj);
            let subj_start = byte_to_char_offset(body, sm.start());
            let subj_end = subj_start + subj.chars().count();
            collector.push(
                subj_canon,
                subj.to_owned(),
                "subject",
                subj_start..subj_end,
                Vec::new(),
            );
        }
    }

    // 5. Capitalized proper names (multi-word Title Case, CamelCase/PascalCase, uppercase acronyms).
    // Skip any span overlapping an already-extracted code, handle, or quoted span.
    let has_upper = body.bytes().any(|b| b.is_ascii_uppercase());
    if has_upper {
        let has_lower = body.bytes().any(|b| b.is_ascii_lowercase());
        if has_lower {
            for m in
                re!(r"\b[A-Z][a-z0-9]{1,20}(?:[ \t-][A-Z][a-z0-9]{1,20}){1,3}\b").find_iter(body)
            {
                if overlaps_mask(&m.range(), &masks) {
                    continue;
                }
                let surface = m.as_str();
                let canon = canonicalize(surface);
                if STOP_PROPER.contains(&canon.as_str()) || valid_codes.contains(&canon) {
                    continue;
                }
                let start = byte_to_char_offset(body, m.start());
                let end = start + surface.chars().count();
                let span = start..end;
                if collector.overlaps(&span) {
                    continue;
                }
                collector.push(canon, surface.to_owned(), "proper", span, Vec::new());
            }

            // CamelCase / PascalCase identifiers (e.g. "EverNook", "PostgreSQL", "DeepSeek").
            for m in re!(r"\b[A-Z][a-z]+[A-Z][A-Za-z0-9]{0,24}\b").find_iter(body) {
                if overlaps_mask(&m.range(), &masks) {
                    continue;
                }
                let surface = m.as_str();
                let canon = canonicalize(surface);
                if valid_codes.contains(&canon) {
                    continue;
                }
                let start = byte_to_char_offset(body, m.start());
                let end = start + surface.chars().count();
                let span = start..end;
                if collector.overlaps(&span) {
                    continue;
                }
                collector.push(canon, surface.to_owned(), "proper", span, Vec::new());
            }
        }

        // Standalone uppercase acronyms (2..=8 letters, e.g. "SQLITE", "HNSW", "MCP", "API").
        for m in re!(r"\b[A-Z]{2,8}\b").find_iter(body) {
            if overlaps_mask(&m.range(), &masks) {
                continue;
            }
            let surface = m.as_str();
            let canon = canonicalize(surface);
            if STOP_PROPER.contains(&canon.as_str()) {
                continue;
            }
            let start = byte_to_char_offset(body, m.start());
            let end = start + surface.chars().count();
            let span = start..end;
            if collector.overlaps(&span) {
                continue;
            }
            collector.push(canon, surface.to_owned(), "proper", span, Vec::new());
        }

        // Mid-sentence single capitalized names (e.g. "switched to Rust", "uses Redis").
        if has_lower {
            for m in re!(r"\b[A-Z][a-z]{2,20}\b").find_iter(body) {
                if overlaps_mask(&m.range(), &masks) {
                    continue;
                }
                // Skip words at the start of a sentence (preceded only by whitespace or sentence stop).
                let prefix = body[..m.start()].trim_end();
                if prefix.is_empty()
                    || prefix.ends_with(['.', '!', '?', '。', '！', '？', '\n', ':', '：'])
                {
                    continue;
                }
                let surface = m.as_str();
                let canon = canonicalize(surface);
                if STOP_PROPER.contains(&canon.as_str()) {
                    continue;
                }
                let start = byte_to_char_offset(body, m.start());
                let end = start + surface.chars().count();
                let span = start..end;
                if collector.overlaps(&span) {
                    continue;
                }
                collector.push(canon, surface.to_owned(), "proper", span, Vec::new());
            }
        }
    }

    let entities = collector.out;

    // 6. Bounded co-occurrence edges between distinct entities in the same memory
    // that do not already share an explicit semantic predicate edge.
    let explicit_pairs: HashSet<(String, String)> = edges
        .iter()
        .map(|e| {
            if e.src_canonical <= e.dst_canonical {
                (e.src_canonical.clone(), e.dst_canonical.clone())
            } else {
                (e.dst_canonical.clone(), e.src_canonical.clone())
            }
        })
        .collect();
    let mut distinct: Vec<(&str, &str)> = Vec::new();
    let mut distinct_seen: HashSet<(&str, &str)> = HashSet::new();
    for ent in &entities {
        let key = (ent.canonical.as_str(), ent.kind.as_str());
        if distinct_seen.insert(key) {
            distinct.push(key);
        }
    }
    if (2..=4).contains(&distinct.len()) {
        let mut added = 0usize;
        'outer: for i in 0..distinct.len() {
            for j in (i + 1)..distinct.len() {
                let (c1, k1) = distinct[i];
                let (c2, k2) = distinct[j];
                if c1 == c2 {
                    continue;
                }
                let (src, dst) = if (c1, k1) <= (c2, k2) {
                    ((c1, k1), (c2, k2))
                } else {
                    ((c2, k2), (c1, k1))
                };
                let pair_key = if src.0 <= dst.0 {
                    (src.0.to_owned(), dst.0.to_owned())
                } else {
                    (dst.0.to_owned(), src.0.to_owned())
                };
                if explicit_pairs.contains(&pair_key) {
                    continue;
                }
                if seen_edges.insert((src.0.to_owned(), "co_occurs".to_owned(), dst.0.to_owned())) {
                    edges.push(ExtractedEdge {
                        src_canonical: src.0.to_owned(),
                        src_kind: src.1.to_owned(),
                        predicate: "co_occurs".to_owned(),
                        dst_canonical: dst.0.to_owned(),
                        dst_kind: dst.1.to_owned(),
                    });
                    added += 1;
                    if added >= MAX_COOCCUR_EDGES {
                        break 'outer;
                    }
                }
            }
        }
    }

    Extraction { entities, edges }
}

/// Extract normalized lookup candidates from a free-text query to match
/// against `entities.canonical` and `entity_aliases.alias`.
pub(crate) fn query_candidates(query: &str) -> Vec<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |term: String| {
        if !term.is_empty() && term.chars().count() <= 64 && seen.insert(term.clone()) {
            out.push(term);
        }
    };

    // 1. Entities extracted directly from the query.
    let extracted = extract_deterministic(trimmed);
    for ent in extracted.entities {
        push(ent.canonical);
        for alias in ent.aliases {
            push(canonicalize(&alias));
        }
    }

    // 2. Normalized full query (for exact entity name lookups like "Project Alpha" or "陶艺教室").
    let norm = canonicalize(trimmed);
    if (2..=32).contains(&norm.chars().count()) {
        push(norm.clone());
    }

    // 3. Object-query head & normalized sub-phrases (for queries like "星桥工作室 地点" or "Project Alpha dependencies").
    let obj = object_query(trimmed);
    for part in obj.split_whitespace() {
        let p = canonicalize(part);
        let len = p.chars().count();
        if (2..=24).contains(&len) && !STOP_PROPER.contains(&p.as_str()) {
            push(p);
        }
    }

    // 4. Sliding 2-word ASCII phrases (e.g. lowercase "project alpha" in "what depends on project alpha?").
    let ascii_words: Vec<&str> = norm
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '@')
        .filter(|w| w.len() >= 2 && !STOP_PROPER.contains(w))
        .collect();
    for pair in ascii_words.windows(2) {
        push(format!("{} {}", pair[0], pair[1]));
    }
    for word in ascii_words {
        if word.len() >= 3 || word.starts_with('@') {
            push(word.to_owned());
        }
    }

    // 5. Contiguous Han runs of 2..=12 chars (stripped of trailing question particles).
    for run in norm.split(|c: char| !is_han(c)).filter(|r| !r.is_empty()) {
        let stripped = run.trim_end_matches(['吗', '呢', '啊', '呀', '的', '了', '是', '在']);
        let len = stripped.chars().count();
        if (2..=12).contains(&len) {
            push(stripped.to_owned());
        }
    }

    out.truncate(16);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_extractor_covers_codes_handles_quotes_han_subject_and_proper_names() {
        let text = "陶艺教室的预约编号是 JM-735，负责人 @alice 在《星桥手册》记录了 Project Alpha 使用 PostgreSQL。";
        let ext = extract_deterministic(text);
        let has = |kind: &str, canonical: &str| {
            ext.entities
                .iter()
                .any(|e| e.kind == kind && e.canonical == canonical)
        };
        assert!(has("code", "jm-735"), "entities: {:?}", ext.entities);
        assert!(has("handle", "@alice"), "entities: {:?}", ext.entities);
        assert!(has("quoted", "星桥手册"), "entities: {:?}", ext.entities);
        assert!(has("subject", "陶艺教室"), "entities: {:?}", ext.entities);
        assert!(
            has("proper", "project alpha"),
            "entities: {:?}",
            ext.entities
        );
        assert!(has("proper", "postgresql"), "entities: {:?}", ext.entities);
        assert!(ext.edges.iter().any(|e| {
            e.src_canonical == "陶艺教室"
                && e.predicate == "预约编号"
                && e.dst_canonical == "jm-735"
        }));

        // Verify scalar offsets slice back to the exact surface strings.
        let chars: Vec<char> = text.chars().collect();
        for ent in &ext.entities {
            let sliced: String = chars[ent.start..ent.end].iter().collect();
            assert_eq!(sliced.trim(), ent.surface);
        }
    }

    #[test]
    fn extractor_never_treats_emails_as_handles() {
        let ext = extract_deterministic("联系 user@example.org 并抄送 @bob。");
        assert!(
            ext.entities
                .iter()
                .any(|e| e.kind == "handle" && e.canonical == "@bob")
        );
        assert!(!ext.entities.iter().any(|e| e.canonical.contains("example")));
    }
}
