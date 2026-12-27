//! Search tokens shared by capture, background jobs and retrieval.
use std::collections::BTreeSet;
use std::fmt::Write;
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

pub fn normalize(text: &str) -> String {
    text.nfkc().case_fold().collect()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
}

// Token order is lexicographic UTF-8 order in the original FTS5 index.
fn token(text: &str) -> String {
    let mut output = String::with_capacity(1 + text.len() * 2);
    output.push('x');
    for byte in text.bytes() {
        write!(output, "{byte:02x}").expect("infallible string formatting");
    }
    output
}

pub fn index_terms(text: &str) -> String {
    let normalized = normalize(text);
    let mut grams = BTreeSet::new();
    for word in words(&normalized) {
        let mut ends = [0; 3];
        for (idx, (pos, ch)) in word.char_indices().enumerate() {
            ends[idx % 3] = pos;
            for start in &ends[..(idx + 1).min(3)] {
                grams.insert(&word[*start..pos + ch.len_utf8()]);
            }
        }
    }
    grams.into_iter().map(token).collect::<Vec<_>>().join(" ")
}

pub fn query_grams(text: &str) -> Vec<String> {
    let mut terms = BTreeSet::new();
    for word in words(&normalize(text)).take(24) {
        let chars: Vec<_> = word.chars().collect();
        let grams: BTreeSet<String> = chars
            .windows(chars.len().min(3))
            .map(|gram| gram.iter().collect())
            .collect();
        terms.extend(grams.into_iter().take(32));
    }
    terms.into_iter().take(96).collect()
}

pub fn query_expression(text: &str, require_all: bool) -> String {
    query_grams(text)
        .iter()
        .map(|gram| format!("\"{}\"", token(gram)))
        .collect::<Vec<_>>()
        .join(if require_all { " AND " } else { " OR " })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_are_compatible_with_legacy_fts_indexes() {
        assert_eq!(
            index_terms("Ａb中"),
            "x61 x6162 x6162e4b8ad x62 x62e4b8ad xe4b8ad"
        );
        assert_eq!(
            query_expression("Ａb中-ß", false),
            r#""x6162e4b8ad" OR "x7373""#
        );
        assert_eq!(query_expression("ABCD", true), r#""x616263" AND "x626364""#);
        assert_eq!(query_grams("甲乙 甲乙 ！"), ["甲乙"]);
        assert_eq!(normalize("Straße ΟΣ Ａ"), "strasse οσ a");
    }
}
