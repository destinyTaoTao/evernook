//! Directed lookups use overlapping Han pairs to recover abbreviations and
//! disambiguate common attributes. Independent clauses, shared sources and
//! explicit literals must survive these filters.
use crate::{
    han_bigrams, object_query, prior_codes,
    record::{Record, rows},
    text::{coordinated, han_all_bigrams, han_runs, is_han, part},
    visibility::Scope,
};
use evernook_storage::{
    Result,
    lexical::{normalize, query_grams},
};
use std::collections::{HashMap, HashSet};

type Terms = HashSet<String>;
type Bigrams = HashSet<(char, char)>;
pub(crate) type Profiles = HashMap<String, Terms>;
type Texts<'a> = HashMap<String, (&'a str, &'a str)>;

fn first_matches(text: &str, covered: &Bigrams) -> Bigrams {
    for run in han_runs(text) {
        let chars = run.chars().collect::<Vec<_>>();
        for (i, &c) in chars.iter().enumerate() {
            let pairs: Bigrams = chars
                .iter()
                .skip(i + 1)
                .take(3)
                .map(|&b| (c, b))
                .filter(|pair| covered.contains(pair))
                .collect();
            if !pairs.is_empty() {
                return pairs;
            }
        }
    }
    Bigrams::new()
}

fn all_pairs(s: &str) -> Bigrams {
    han_all_bigrams(s)
}

struct Pairs {
    direct: Bigrams,
    possible: Bigrams,
    joint: Bigrams,
}

impl Pairs {
    fn new(query: &str) -> Self {
        let direct = han_bigrams(query, false);
        let possible = han_all_bigrams(query);
        let mut joint = Bigrams::new();
        let normalized = normalize(query);
        let words = normalized.split_whitespace().collect::<Vec<_>>();
        if words.len() >= 3
            && (3..=4).contains(&words[0].chars().count())
            && words[1].chars().count() == 2
            && words[2].chars().count() == 2
            && words.iter().all(|word| word.chars().all(is_han))
            && !coordinated(&normalized)
            && !normalized.contains(['\r', '\n'])
        {
            joint.insert((
                words[0].chars().next().unwrap(),
                words[0].chars().next_back().unwrap(),
            ));
            joint.insert((
                words[1].chars().next().unwrap(),
                words[2].chars().next_back().unwrap(),
            ));
        }
        Self {
            direct,
            possible,
            joint,
        }
    }

    fn support(&self, text: &str) -> Bigrams {
        &(&self.possible & &han_bigrams(text, false)) | &(&self.direct & &han_bigrams(text, true))
    }

    fn profile(&self, text: &str) -> (bool, Bigrams) {
        if self.direct.is_empty() {
            return (false, Bigrams::new());
        }
        let pairs = han_bigrams(text, false);
        let mut hits = &(&self.possible & &pairs) | &(&self.direct & &han_bigrams(text, true));
        if self.joint.len() == 2 && self.joint.is_subset(&pairs) {
            hits.extend(self.joint.iter().copied());
        }
        (!self.direct.is_disjoint(&pairs), hits)
    }
}

fn weak_profiles(query: &str, records: &[Record], pairs: &Pairs) -> Terms {
    if records.len() < 2 {
        return Terms::new();
    }
    let support = records
        .iter()
        .map(|r| pairs.profile(&r.body).1)
        .collect::<Vec<_>>();
    if !support.iter().any(|s| s.len() > 1) {
        return Terms::new();
    }
    let covered: Bigrams = support.iter().flatten().copied().collect();
    let anchors: Bigrams = normalize(query)
        .split(['、', '，', ',', '；', ';', '\n', '和', '与', '及'])
        .flat_map(|part| first_matches(part, &covered))
        .collect();
    let terms = query_grams(query)
        .into_iter()
        .filter(|s| !s.chars().any(is_han))
        .collect::<Vec<_>>();
    records
        .iter()
        .zip(support)
        .filter(|(record, hits)| {
            hits.len() == 1 && hits.is_disjoint(&anchors) && {
                let body = normalize(&record.body);
                !terms.iter().any(|term| body.contains(term))
            }
        })
        .map(|(m, _)| m.id.clone())
        .collect()
}

pub(crate) fn select(
    scope: &Scope<'_>,
    query: &str,
    mut hits: Vec<Record>,
    recent: Vec<Record>,
    directed: bool,
) -> Result<(Vec<Record>, Terms)> {
    let seen: Terms = hits.iter().map(|m| m.id.clone()).collect();
    let remaining = recent.into_iter().filter(|m| !seen.contains(&m.id));
    let mut suppressed = Terms::new();
    if !directed {
        hits.extend(remaining);
        return Ok((hits, suppressed));
    }
    let pairs = Pairs::new(query);
    let mut approximate = Vec::new();
    for row in remaining {
        let (literal, support) = pairs.profile(&row.body);
        if literal {
            hits.push(row);
        } else if !support.is_empty() {
            approximate.push((row, support.len()));
        }
    }
    let fallback = hits.is_empty();
    hits.extend(
        approximate
            .into_iter()
            .filter_map(|(r, n)| (n > 1 || fallback).then_some(r)),
    );
    let weak = weak_profiles(query, &hits, &pairs);
    if !weak.is_empty() {
        let mut shared = Terms::new();
        let keys = serde_json::to_string(&hits.iter().map(|m| &m.id).collect::<Vec<_>>())?;
        for r in rows(
            scope.db,
            "SELECT memory,evidence FROM refs WHERE memory IN (SELECT value FROM json_each(?))",
            [keys],
        )? {
            let bucket = if weak.contains(r["memory"].as_str().unwrap()) {
                &mut suppressed
            } else {
                &mut shared
            };
            bucket.insert(r["evidence"].as_str().unwrap().to_owned());
        }
        suppressed.retain(|id| !shared.contains(id));
        hits.retain(|r| !weak.contains(&r.id));
    }
    Ok((hits, suppressed))
}

fn term_hits(body: &str, terms: &Terms) -> Terms {
    terms
        .iter()
        .filter(|term| body.contains(*term))
        .cloned()
        .collect()
}

pub(crate) fn weak_profile_sources(query: &str, texts: &Texts<'_>, profiles: &Profiles) -> Terms {
    let mut weak = Terms::new();
    if texts.len() < 2 || profiles.is_empty() {
        return weak;
    }
    let query = normalize(query);
    let words = re!(r"[\p{L}\p{N}_]+")
        .find_iter(&query)
        .map(|m| m.as_str())
        .collect::<Vec<_>>();
    if words.len() < 2 || coordinated(&query) || query.contains(['、', '，', ',', '；', ';', '\n'])
    {
        return weak;
    }
    let pairs = Pairs::new(&query);
    if pairs.direct.is_empty() {
        return weak;
    }
    let support = texts
        .iter()
        .map(|(id, (raw, _))| (id, pairs.support(raw)))
        .collect::<HashMap<_, _>>();
    let covered: Bigrams = support.values().flatten().copied().collect();
    let Some(head) = words
        .iter()
        .find(|word| !first_matches(word, &covered).is_empty())
    else {
        return weak;
    };
    let object = all_pairs(head);
    let mut terms: Terms = query_grams(&query).into_iter().collect();
    terms.extend(words.into_iter().map(String::from));
    let literals: Terms = terms
        .iter()
        .filter(|word| !word.chars().all(is_han))
        .cloned()
        .collect();
    let mut anchors = Vec::new();
    for (key, profile) in profiles {
        let Some((_, displayed)) = texts.get(key) else {
            continue;
        };
        let shown = normalize(displayed);
        let visible = pairs.support(&shown);
        let shared = &object & &visible;
        if profile
            .iter()
            .any(|body| !pairs.support(body).is_disjoint(&shared))
        {
            anchors.push((visible, term_hits(&shown, &terms)));
        }
    }
    if anchors.is_empty() {
        return weak;
    }
    for (key, (raw, shown)) in texts {
        if profiles.contains_key(key) || !support[key].is_disjoint(&object) {
            continue;
        }
        let hits = term_hits(&normalize(raw), &terms);
        let shown = normalize(shown);
        if !hits.is_empty()
            && hits.is_disjoint(&literals)
            && hits.iter().all(|term| shown.contains(term))
            && anchors
                .iter()
                .any(|(pairs, terms)| support[key].is_subset(pairs) && hits.is_subset(terms))
        {
            weak.insert(key.clone());
        }
    }
    weak
}

fn contexts(text: &str, pairs: &Bigrams) -> Terms {
    let mut contexts = Terms::new();
    for run in han_runs(text) {
        let chars = run.chars().collect::<Vec<_>>();
        for (i, phrase) in chars.windows(4).enumerate() {
            let p0 = (phrase[0], phrase[1]);
            let p1 = (phrase[1], phrase[2]);
            let p2 = (phrase[2], phrase[3]);
            let m0 = pairs.contains(&p0);
            let m1 = pairs.contains(&p1) && (!m0 || p1 != p0);
            let m2 = pairs.contains(&p2) && (!m0 || p2 != p0) && (!m1 || p2 != p1);
            let count = usize::from(m0) + usize::from(m1) + usize::from(m2);
            if count >= 2 {
                contexts.insert(phrase.iter().collect());
            }
            if let Some(extended) = chars.get(i..i + 5)
                && (count > 0 || pairs.contains(&(extended[3], extended[4])))
            {
                contexts.insert(extended.iter().collect());
            }
        }
    }
    contexts
}

pub(crate) fn weak_originals(query: &str, texts: &[(&str, &str)]) -> HashSet<usize> {
    let query = object_query(query);
    let mut weak = HashSet::new();
    if texts.len() < 2
        || !re!(r"^[\p{L}\p{N}_]+(?:[ \t]+[\p{L}\p{N}_]+)+$").is_match(&query)
        || coordinated(&query)
    {
        return weak;
    }
    let words = query.split_whitespace().collect::<Vec<_>>();
    let head = words[0];
    if head.chars().count() < 3 || !head.chars().all(is_han) {
        return weak;
    }
    let tail = &words[1..];
    let pairs = han_bigrams(&tail.join(" "), false);
    if pairs.is_empty() {
        return weak;
    }
    let terms: Terms = query_grams(&query).into_iter().collect();
    let protected_bigrams = han_bigrams(head, false);
    let protected_terms: Vec<&str> = terms
        .iter()
        .filter(|s| !s.chars().all(is_han))
        .map(String::as_str)
        .collect();
    let shown = texts
        .iter()
        .map(|(_, display)| normalize(display))
        .collect::<Vec<_>>();
    let anchors = shown
        .iter()
        .filter(|body| body.contains(head))
        .map(|body| (term_hits(body, &terms), contexts(body, &pairs)))
        .collect::<Vec<_>>();
    if anchors.is_empty() {
        return weak;
    }
    for (i, (original, _)) in texts.iter().enumerate() {
        let body = normalize(original);
        if !protected_bigrams.is_disjoint(&han_bigrams(&body, false))
            || protected_terms.iter().any(|s| body.contains(s))
        {
            continue;
        }
        let Some((subject, _)) = body.trim_start().split_once('的') else {
            continue;
        };
        if subject.chars().count() < 3
            || !subject.chars().all(is_han)
            || re!(r"^(?:这|那|该|本次|同一|上述|刚才|更正|补充)").is_match(subject)
            || !shown[i].trim_start().starts_with(&format!("{subject}的"))
        {
            continue;
        }
        let hits = term_hits(&body, &terms);
        let longer = tail
            .iter()
            .copied()
            .filter(|term| term.chars().count() > 2 && body.contains(*term))
            .collect::<Vec<_>>();
        let mut phrases = contexts(&shown[i], &pairs);
        phrases.retain(|phrase| longer.iter().all(|word| phrase.contains(*word)));
        if !hits.is_empty()
            && anchors
                .iter()
                .any(|(terms, support)| hits.is_subset(terms) && !phrases.is_disjoint(support))
        {
            weak.insert(i);
        }
    }
    weak
}

/// When subjects share a noun and field, keep explicit multi-object queries
/// and follow-ups. Compare complete codes in the displayed spans only.
pub(crate) fn rivals(query: &str, texts: &[(&str, &str)]) -> HashSet<usize> {
    let segmented = object_query(query);
    let parts = segmented.split_whitespace().collect::<Vec<_>>();
    let mut rivals = HashSet::new();
    if !(2..=4).contains(&parts.len())
        || !(4..=24).contains(&parts[0].chars().count())
        || !parts
            .iter()
            .all(|word| word.chars().count() >= 2 && word.chars().all(is_han))
        || coordinated(query)
    {
        return rivals;
    }
    let head = parts[0];
    let mut fields = parts[1..].to_vec();
    let name = if head.chars().count() >= 6 {
        fields.insert(0, part(head, 4, usize::MAX));
        part(head, 0, 4)
    } else {
        head
    };
    if re!(r"^(?:这|那|该|本|同|上|刚|前|后|我们|全部|所有|哪个)").is_match(name) {
        return rivals;
    }
    let prefix = part(name, 0, 2);
    let suffix = part(name, 2, usize::MAX);
    let mut supported = Terms::new();
    let mut shown = Vec::new();
    for (i, (_, body)) in texts.iter().enumerate() {
        if fields.iter().all(|field| body.contains(field)) {
            let codes = prior_codes(&normalize(body));
            if let Some((_, rest)) = body.split_once(name)
                && fields.iter().all(|field| rest.contains(field))
            {
                supported.extend(codes.iter().cloned());
            }
            shown.push((i, codes));
        }
    }
    if supported.is_empty()
        && (fields.len() < 2
            || shown
                .iter()
                .flat_map(|(_, s)| s)
                .collect::<HashSet<_>>()
                .len()
                != 1
            || texts.iter().any(|(original, _)| original.contains(prefix)))
    {
        return rivals;
    }
    for (i, codes) in shown {
        let (raw, body) = texts[i];
        if codes.is_empty() || !codes.is_disjoint(&supported) || raw.contains(prefix) {
            continue;
        }
        let Some((before, _)) = body.split_once(suffix) else {
            continue;
        };
        if supported.is_empty()
            && before
                .chars()
                .rev()
                .nth(2)
                .is_some_and(|c| is_han(c) && !"在去到往取于".contains(c))
        {
            continue;
        }
        let n = before.chars().count();
        let other = part(before, n.saturating_sub(2), n);
        if n >= 2
            && other.chars().all(is_han)
            && !query.contains(&format!("{other}{suffix}"))
            && !re!(r"^[这那该本同上刚前后]").is_match(other)
            && !coordinated(body)
            && !other.chars().any(|c| prefix.contains(c))
        {
            rivals.insert(i);
        }
    }
    rivals
}
