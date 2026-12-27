//! Optional lexical expansion for older fact versions. The FTS probe is only
//! a candidate generator. Verify every clue in the exact text sent to the model.
use evernook_memory::prior_codes;
use evernook_storage::lexical::{normalize, query_expression};
use regex::Regex;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};
use unicode_normalization::UnicodeNormalization;

static CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-z][a-z0-9]*(?:[-_][a-z0-9]+)*").unwrap());
static NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Z][a-z]{2,31}(?:[ \t]+[A-Z][a-z]{2,31})+").unwrap());
static HAN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\u{3400}-\u{4dbf}\u{4e00}-\u{9fff}\u{20000}-\u{2ee5f}\u{30000}-\u{3347f}]+")
        .unwrap()
});

pub fn code_subject(statement: &str) -> Option<String> {
    static CONDITIONAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("提醒|待办|不|可能|还是|或者|是否|假如|假设|如果|好像|也许|据说").unwrap()
    });
    let statement = normalize(statement);
    let statement = statement.trim().trim_end_matches(['。', '.']);
    let codes = prior_codes(statement);
    if codes.len() != 1 {
        return None;
    }
    let (prefix, suffix) = statement.split_once(codes.iter().next()?)?;
    let prefix = prefix.trim_end();
    if !suffix.is_empty()
        || !prefix.chars().all(char::is_alphabetic)
        || CONDITIONAL.is_match(prefix)
    {
        return None;
    }
    ["是", "为", "改成", "换成"].into_iter().find_map(|verb| {
        prefix
            .strip_suffix(verb)
            .filter(|s| s.chars().count() >= 3)
            .map(str::to_owned)
    })
}

fn ascii_token(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

pub fn complete_words(text: &str, left: bool, right: bool) -> String {
    static TITLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Z][a-z]*(?:[ \t]+[A-Z][a-z]*)+").unwrap());
    if !(left || right) {
        return text.into();
    }
    let text: String = text.nfkc().collect();
    let mut start = if left {
        text.len() - text.trim_start_matches(ascii_token).len()
    } else {
        0
    };
    let mut end = if right {
        text.trim_end_matches(ascii_token).len()
    } else {
        text.len()
    };
    if start != 0 || end != text.len() {
        for title in TITLE.find_iter(&text) {
            if title.start() < start {
                start = start.max(title.end());
            }
            if title.end() > end {
                end = end.min(title.start());
            }
        }
    }
    text.get(start..end).unwrap_or_default().into()
}

fn complete_matches<'a>(text: &'a str, pattern: &'a Regex) -> impl Iterator<Item = &'a str> {
    pattern
        .find_iter(text)
        .filter(|m| {
            !text[..m.start()].ends_with(ascii_token) && !text[m.end()..].starts_with(ascii_token)
        })
        .map(|m| m.as_str())
}

fn literals(text: &str) -> Vec<String> {
    let mut phrases = Vec::new();
    for token in complete_matches(&normalize(text), &CODE) {
        if (5..=64).contains(&token.len()) {
            let digits = token.bytes().filter(u8::is_ascii_digit).count();
            if digits > 0
                && (token.contains(['-', '_'])
                    || digits >= 2 && token.as_bytes()[1].is_ascii_alphabetic())
            {
                phrases.push(token.into());
            }
        }
    }
    for name in complete_matches(&text.nfkc().collect::<String>(), &NAME) {
        let words = name
            .strip_prefix("The ")
            .unwrap_or(name)
            .split_ascii_whitespace()
            .collect::<Vec<_>>();
        if (2..=5).contains(&words.len()) {
            phrases.push(words.join(" ").to_ascii_lowercase());
        }
    }
    phrases
}

#[derive(Default)]
pub struct FactClues {
    literals: HashSet<String>,
    names: HashMap<String, HashSet<Vec<char>>>,
    pub expression: String,
}

impl FactClues {
    pub fn new(windows: impl Iterator<Item = String>) -> Self {
        let mut result = Self::default();
        let mut probes = BTreeSet::new();
        for text in windows {
            let mut phrases = literals(&text);
            result.literals.extend(phrases.iter().cloned());
            for run in HAN.find_iter(&normalize(&text)) {
                let word: Vec<_> = run.as_str().chars().collect();
                if word.len() == 4 {
                    result.literals.insert(run.as_str().into());
                    phrases.push(run.as_str().into());
                }
                for (start, prefix) in word.windows(5).enumerate() {
                    let prefix = prefix.iter().collect::<String>();
                    result
                        .names
                        .entry(prefix.clone())
                        .or_default()
                        .insert(word[start..word.len().min(start + 25)].to_vec());
                    phrases.push(prefix);
                }
            }
            let mut seen = HashSet::new();
            phrases.retain(|s| seen.insert(s.clone()));
            if phrases.len() > 16 {
                probes.extend(phrases[..8].iter().cloned());
                let rest = &phrases[8..];
                for i in 0..8 {
                    probes.insert(rest[i * (rest.len() - 1) / 7].clone());
                }
            } else {
                probes.extend(phrases);
            }
        }
        result.expression = probes
            .into_iter()
            .map(|phrase| {
                let tokens = query_expression(&phrase, true);
                format!(
                    "({})",
                    tokens
                        .split(" AND ")
                        .take(5)
                        .collect::<Vec<_>>()
                        .join(" AND ")
                )
            })
            .collect::<Vec<_>>()
            .join(" OR ");
        result
    }

    pub fn matches(&self, preview: &str) -> HashSet<String> {
        const SUFFIXES: [&str; 9] = [
            "地点", "地址", "位置", "时间", "日期", "编号", "号码", "金额", "数量",
        ];
        let mut overlap: HashSet<_> = literals(preview)
            .into_iter()
            .filter(|word| self.literals.contains(word))
            .collect();
        let text = normalize(preview);
        let Some(first) = HAN
            .find_iter(&text)
            .find(|m| m.as_str().chars().count() >= 4)
        else {
            return overlap;
        };
        let subject: Vec<_> = first.as_str().chars().collect();
        if subject.len() == 4 && self.literals.contains(first.as_str()) {
            overlap.insert(first.as_str().into());
        }
        if subject[..4].contains(&'的') {
            return overlap;
        }
        let prefix = subject.iter().take(5).collect::<String>();
        for mention in self.names.get(&prefix).into_iter().flatten() {
            for width in 5..=subject.len().min(mention.len()).min(24) {
                if subject[width - 1] != mention[width - 1] {
                    break;
                }
                let a = &subject[width..];
                let b = &mention[width..];
                let boundary = |tail: &[char]| {
                    matches!(
                        tail,
                        [] | ['的' | '由' | '每' | '改' | '换' | '迁', ..] | ['位', '于', ..]
                    )
                };
                if boundary(a) || boundary(b) || ((a[0] != b[0]) && (a[0] == '是' || b[0] == '是'))
                {
                    let common = subject[..width].iter().collect::<String>();
                    if !SUFFIXES.iter().any(|suffix| common.ends_with(suffix)) {
                        overlap.insert(common);
                    }
                    break;
                }
            }
        }
        overlap
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whole_clues_can_match_outside_the_recency_window() {
        let clues = FactClues::new(
            [
                "请更正青岚艺术中心的地址，单号 AB-2043".into(),
                "Red Cedar Workshop".into(),
            ]
            .into_iter(),
        );
        assert!(!clues.expression.is_empty());
        assert_eq!(
            clues.matches("青岚艺术中心位于西站。"),
            HashSet::from(["青岚艺术中心".into()])
        );
        assert!(clues.matches("青岚艺术工作室位于西站。").is_empty());
        assert!(clues.matches("AB-20439").is_empty());
        assert!(clues.matches("AB-2043").contains("ab-2043"));
        assert!(
            clues
                .matches("Red Cedar Workshop")
                .contains("red cedar workshop")
        );
        assert!(
            clues
                .matches(&complete_words("Red Cedar Workshop", false, true))
                .is_empty()
        );
        assert!(
            clues
                .matches(&complete_words("AB-2043", true, false))
                .is_empty()
        );
    }
}
