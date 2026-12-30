//! Search tokens shared by capture, background jobs and retrieval.
use std::collections::BTreeSet;
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

const HEX: [u8; 16] = *b"0123456789abcdef";

pub fn normalize(text: &str) -> String {
    text.nfkc().case_fold().collect()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
}

// Token order is lexicographic UTF-8 order in the original FTS5 index.
#[inline]
fn push_token(out: &mut Vec<u8>, text: &str) {
    out.push(b'x');
    for &byte in text.as_bytes() {
        out.push(HEX[(byte >> 4) as usize]);
        out.push(HEX[(byte & 0x0f) as usize]);
    }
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
    if grams.is_empty() {
        return String::new();
    }
    let total_len: usize =
        grams.iter().map(|gram| 1 + gram.len() * 2).sum::<usize>() + grams.len() - 1;
    let mut out = Vec::with_capacity(total_len);
    for (idx, gram) in grams.into_iter().enumerate() {
        if idx > 0 {
            out.push(b' ');
        }
        push_token(&mut out, gram);
    }
    debug_assert_eq!(out.len(), total_len);
    String::from_utf8(out).expect("hex tokens are ASCII")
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
    let grams = query_grams(text);
    if grams.is_empty() {
        return String::new();
    }
    let sep: &[u8] = if require_all { b" AND " } else { b" OR " };
    let total_len: usize =
        grams.iter().map(|gram| 3 + gram.len() * 2).sum::<usize>() + sep.len() * (grams.len() - 1);
    let mut out = Vec::with_capacity(total_len);
    for (idx, gram) in grams.iter().enumerate() {
        if idx > 0 {
            out.extend_from_slice(sep);
        }
        out.push(b'"');
        push_token(&mut out, gram);
        out.push(b'"');
    }
    debug_assert_eq!(out.len(), total_len);
    String::from_utf8(out).expect("hex query expression is ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    fn legacy_token(text: &str) -> String {
        let mut output = String::with_capacity(1 + text.len() * 2);
        output.push('x');
        for byte in text.bytes() {
            write!(output, "{byte:02x}").expect("infallible string formatting");
        }
        output
    }

    fn legacy_index_terms(text: &str) -> String {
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
        grams
            .into_iter()
            .map(legacy_token)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn legacy_query_expression(text: &str, require_all: bool) -> String {
        query_grams(text)
            .iter()
            .map(|gram| format!("\"{}\"", legacy_token(gram)))
            .collect::<Vec<_>>()
            .join(if require_all { " AND " } else { " OR " })
    }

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

    #[test]
    fn hex_lut_matches_legacy_formatter_byte_for_byte() {
        let samples = [
            "",
            "   \t\r\n  ",
            "!@#$%^&*()-+=[]{}|;:'\",.<>?/`~",
            "a",
            "ab",
            "abc",
            "JM-735_alpha_BETA_0123456789",
            "纸样编号是 JM-735，请核对原话。",
            "日本語テスト・カタカナ・ひらがな・한국어 테스트",
            "Straße ΟΣ ＡＢＣ １２３ ﬁ ﬂ ① ②",
            "🎉🚀✨ café naïve résumé 👨‍👩‍👧‍👦 a🎉b 中文🎉测试",
            "___underscore___ _a_ _1_2_",
            "mixed 12-AB9 / 24CD8 — 轻舟音乐会 CY-123 (v0.7.0)!\nline2: 记忆观察台",
        ];
        for sample in samples {
            assert_eq!(
                index_terms(sample),
                legacy_index_terms(sample),
                "index_terms mismatch for {sample:?}"
            );
            for require_all in [false, true] {
                assert_eq!(
                    query_expression(sample, require_all),
                    legacy_query_expression(sample, require_all),
                    "query_expression mismatch for {sample:?} require_all={require_all}"
                );
            }
        }
    }
}
