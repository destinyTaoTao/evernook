//! All evidence offsets are Unicode scalar counts, including on Windows.
//! Match identifiers and private data on the whole source before slicing.
use evernook_storage::{Result, credential_signal, lexical::normalize};
use std::collections::HashSet;
use std::ops::Range;
use unicode_normalization::UnicodeNormalization;

pub(crate) fn byte_range(text: &str, start: usize, end: usize) -> Range<usize> {
    if start >= end {
        return 0..0;
    }
    if text.is_ascii() {
        return start.min(text.len())..end.min(text.len());
    }
    let mut chars = text.char_indices();
    let Some((lo, _)) = chars.nth(start) else {
        return text.len()..text.len();
    };
    let hi = chars.nth(end - start - 1).map_or(text.len(), |(i, _)| i);
    lo..hi
}

pub(crate) fn part(text: &str, start: usize, end: usize) -> &str {
    &text[byte_range(text, start, end)]
}

fn phone_extension(suffix: &str) -> usize {
    re!(r"(?i)^[ \t]*-?[ \t]*(?:ext(?:ension)?\.?|x|转(?:分机)?|分机)[ \t:：#-]*\d+")
        .find(suffix)
        .map_or(0, |m| m.end())
}

fn identifier_or_time(text: &str, range: Range<usize>) -> bool {
    let left = &text[..range.start];
    let right = &text[range.end..];
    let number = &text[range];
    // Han and kana can abut a telephone number without any spaces.
    let code = |c: char| {
        c == '_'
            || c.is_alphabetic()
                && !is_han(c)
                && !matches!(c, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{ff66}'..='\u{ff9f}')
    };
    let code_prefix = left.strip_suffix('-').unwrap_or(left).ends_with(code);
    let code_suffix =
        right.strip_prefix('-').unwrap_or(right).starts_with(code) && phone_extension(right) == 0;
    if code_prefix || code_suffix {
        // A trailing label ("...-office") can follow several groups. Do not
        // consume a separate alphanumeric ID after a number, e.g. "Tel ... 2B".
        let lead = if code_suffix && right.starts_with('-') {
            left.trim_end_matches(|c: char| c.is_ascii_digit() || " ()-".contains(c))
        } else {
            left
        };
        if !re!(r"(?i)(?:(?-u:\b)(?:tel|telephone|phone|mobile|fax|call|contact|sms)|电话|電話|手机|手機|传真|傳真)[ \t:：+-]*$").is_match(lead) {
            return true;
        }
    }
    if number.len() == 10
        && number.as_bytes()[4] == b'-'
        && !right.starts_with(char::is_numeric)
        && chrono::NaiveDate::parse_from_str(number, "%Y-%m-%d").is_ok()
    {
        return true;
    }
    if number.len() <= 2
        && (left
            .strip_suffix(':')
            .is_some_and(|s| s.ends_with(char::is_numeric))
            || right
                .strip_prefix(':')
                .is_some_and(|s| s.starts_with(char::is_numeric)))
    {
        return true;
    }
    number.len() >= 8
        && re!(r"(?:编号|编码|订单号|工单号|运单号|快递单号|流水号|序列号|申请号|批号)[ \t:：#]*(?:是|为)?[ \t]*$").is_match(left)
}

pub(crate) fn masked_spans(text: &str) -> Vec<Range<usize>> {
    // Split around identifiers before matching phones. Discarding an entire
    // greedy match after the fact skips the phone in "K9 202 555 0148 2B".
    // All offsets stay relative to the original, unmodified UTF-8 text.
    // Prefer an ASCII domain so intervening CJK prose and a second dotted
    // mailbox cannot become part of the first domain. Keep Unicode fallback.
    let tokens = re!(
        r#"(?i)[\w.!#$%&'*+/=?^\x60{|}~-]+@(?:[a-z0-9_.-]+|[\w.-]+)\.[a-z]{2,}(?-u:\b)|https?://[^\s<>"']+|[a-z]:[\\/][^\s<>"']+|[0-9]{4}-[0-9]{2}-[0-9]{2}|\d+"#
    );
    let mut out = Vec::new();
    let mut start = 0;
    let phones = |from: usize, to: usize, out: &mut Vec<Range<usize>>| {
        for m in re!(r"\+?\d[\d() -]{7,}\d").find_iter(&text[from..to]) {
            let end = from + m.end();
            // An extension such as "-x42" can itself look like a separate
            // identifier. Check the original suffix before clipping a quote.
            out.push(from + m.start()..end + phone_extension(&text[end..]));
        }
    };
    for token in tokens.find_iter(text) {
        let contact = token.as_str().contains(['@', ':']);
        if !contact && !identifier_or_time(text, token.range()) {
            continue;
        }
        let mut range = token.range();
        // A Unicode word boundary would miss the end of "a@b.org再确认".
        // Keep a leading run of prose only when a separate local part follows.
        if let Some((local, _)) = token.as_str().split_once('@')
            && let Some(prefix) =
                re!(r"^[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}ーｰ]+").find(local)
            && local[prefix.end()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        {
            range.start += prefix.end();
        }
        phones(start, range.start, &mut out);
        if contact {
            out.push(range);
        }
        start = token.end();
    }
    phones(start, text.len(), &mut out);
    out
}

pub fn source_span(text: &str, start: usize, end: usize, remote: bool) -> Result<String> {
    let excerpt = byte_range(text, start, end);
    if !remote {
        return Ok(text[excerpt].to_owned());
    }
    if credential_signal(text) {
        return Err("unsafe_model_input".into());
    }
    if excerpt.is_empty() {
        return Ok(String::new());
    }
    let mut cursor = excerpt.start;
    let last = excerpt.end;
    let mut result = String::new();
    for range in masked_spans(text) {
        if range.end <= cursor {
            continue;
        }
        if range.start >= last {
            break;
        }
        result.push_str(&text[cursor..cursor.max(range.start)]);
        result.push_str("[redacted]");
        cursor = last.min(range.end);
    }
    result.push_str(&text[cursor..last]);
    Ok(result)
}

pub fn redact_for_egress(text: &str) -> Result<String> {
    source_span(text, 0, text.chars().count(), true)
}

pub(crate) fn is_han(c: char) -> bool {
    matches!(c,'\u{3400}'..='\u{4dbf}'|'\u{4e00}'..='\u{9fff}'|'\u{20000}'..='\u{2ee5f}'|'\u{30000}'..='\u{3347f}')
}

pub(crate) fn han_runs(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c| !is_han(c)).filter(|r| !r.is_empty())
}

pub fn han_bigrams(text: &str, skipped: bool) -> HashSet<(char, char)> {
    let mut pairs = HashSet::new();
    for run in han_runs(&normalize(text)) {
        if !skipped {
            let mut iter = run.chars();
            if let Some(mut prev) = iter.next() {
                for c in iter {
                    pairs.insert((prev, c));
                    prev = c;
                }
            }
        } else {
            let mut ring = ['\0'; 3];
            for (count, c) in run.chars().enumerate() {
                if count >= 2 {
                    pairs.insert((ring[(count - 2) % 3], c));
                }
                if count >= 3 {
                    pairs.insert((ring[(count - 3) % 3], c));
                }
                ring[count % 3] = c;
            }
        }
    }
    pairs
}

pub(crate) fn han_all_bigrams(text: &str) -> HashSet<(char, char)> {
    let mut pairs = HashSet::new();
    for run in han_runs(&normalize(text)) {
        let mut ring = ['\0'; 3];
        for (count, c) in run.chars().enumerate() {
            if count >= 1 {
                pairs.insert((ring[(count - 1) % 3], c));
            }
            if count >= 2 {
                pairs.insert((ring[(count - 2) % 3], c));
            }
            if count >= 3 {
                pairs.insert((ring[(count - 3) % 3], c));
            }
            ring[count % 3] = c;
        }
    }
    pairs
}

pub(crate) fn coordinated(s: &str) -> bool {
    re!(r"和|与|及|或者|还是|分别|还有").is_match(s)
}

pub fn object_query(query: &str) -> String {
    let mut q = normalize(query).trim().trim_end_matches('?').to_owned();
    if q.matches('的').count() == 1 && q.chars().all(is_han) {
        q = q.replace('的', " ");
    }
    if q.contains(' ') {
        q = re!(r"(\w\w)(?:现在|目前)?(?:是?在哪里|是?在哪儿|是什么|是几点)呢?$")
            .replace(&q, "$1")
            .into_owned();
    }
    q
}

// Return the normalized token and normalized scalar offset. Han boundaries
// can directly abut codes. Joiners, combining marks and redaction markers
// cannot turn a prefix into a match.
pub(crate) fn code_tokens(normalized: &str) -> Vec<(String, usize)> {
    let split=re!(r"[\u{3400}-\u{4dbf}\u{4e00}-\u{9fff}\u{20000}-\u{2ee5f}\u{30000}-\u{3347f}]+[\u{fe00}-\u{fe0f}\u{e0100}-\u{e01ef}]*(?:——)?")
        .replace_all(normalized,|m:&regex::Captures<'_>| " ".repeat(m[0].chars().count()));
    let mut result = Vec::new();
    let mut offset = 0;
    let mut from = 0;
    for m in re!(r"[\p{L}\p{N}_‐-]+").find_iter(&split) {
        let word = m.as_str();
        if !word.chars().all(|c| c.is_ascii() || c == '‐')
            || !word.bytes().any(|c| c.is_ascii_alphabetic())
            || !word.bytes().any(|c| c.is_ascii_digit())
            || re!(r"^[0-9]+e-?[0-9]+$").is_match(word)
        {
            continue;
        }
        let before = &split[..m.start()];
        let after = &split[m.end()..];
        if before.ends_with("[redacted]") || after.starts_with("[redacted]") {
            continue;
        }
        let edge = |c: char| re!(r"[\p{M}\p{Cf}\p{Pc}\p{Pd}]").is_match(c.encode_utf8(&mut [0; 4]));
        if before.chars().next_back().is_some_and(edge) || after.chars().next().is_some_and(edge) {
            continue;
        }
        offset += split[from..m.start()].chars().count();
        from = m.start();
        result.push((word.to_owned(), offset));
    }
    result
}

pub(crate) fn suffix(word: &str) -> bool {
    re!(r"^[0-9]+[a-z]+$").is_match(word)
}

pub fn prior_codes(normalized: &str) -> HashSet<String> {
    code_tokens(normalized).into_iter().filter_map(|(word,start)| {
        let ambiguous=suffix(&word)||re!(r"^[0-9]+-?(?:[kcm]?m[23]?|[mk]?g|m?l|lbs?|oz|ft|in|yd|mi|[kmg]?hz|[kmg]?b|ms|s|min|hr)$").is_match(&word);
        (!ambiguous || re!(r"(?:(?:编号|单号|号码|编码)(?:\s*[是为])?|\b(?:serial(?:\s+number)?|identifier|code)(?:\s+is)?)[\s:#]*$").is_match(part(normalized,0,start))).then_some(word)
    }).collect()
}

pub fn draft_codes(body: &str) -> HashSet<String> {
    let expected = prior_codes(&normalize(body));
    code_tokens(&body.nfkc().collect::<String>())
        .into_iter()
        .map(|(word, _)| word)
        .filter(|word| expected.contains(&word.to_lowercase()))
        .collect()
}

pub fn quoted_codes(text: &str, start: usize, end: usize) -> HashSet<String> {
    let left = part(text, start.saturating_sub(1), start)
        .nfkc()
        .collect::<String>();
    let quote = part(text, start, end).nfkc().collect::<String>();
    let right = part(text, end, end.saturating_add(1))
        .nfkc()
        .collect::<String>();
    let first = left.chars().count();
    let last = first + quote.chars().count();
    code_tokens(&format!("{left}{quote}{right}"))
        .into_iter()
        .filter_map(|(word, pos)| {
            (first <= pos && pos + word.chars().count() <= last).then_some(word)
        })
        .collect()
}

fn named_field(text: &str) -> Option<(&str, &str)> {
    let mut fields = han_runs(text).filter_map(|run| {
        let (subject, mut field) = run.split_once('的')?;
        if field.chars().count() >= 3 {
            field = field.strip_prefix('新').unwrap_or(field);
        }
        ((4..=24).contains(&subject.chars().count())
            && field.chars().count() >= 2
            && !field.contains('的')
            && !re!(r"^(?:这|那|该|本次|同一|上述|刚才)").is_match(subject)
            && !coordinated(subject))
        .then(|| (subject, part(field, 0, 2)))
    });
    let single = fields.next()?;
    fields.next().is_none().then_some(single)
}

pub fn conflicting_code_subject(head: &str, statements: &[&str]) -> bool {
    let Some((name, field)) = named_field(head) else {
        return false;
    };
    if prior_codes(&normalize(head)).is_empty() {
        return false;
    }
    statements.iter().any(|text| {
        let Some((other, attr)) = named_field(text) else {
            return false;
        };
        field == attr
            && !prior_codes(&normalize(text)).is_empty()
            && part(other, other.chars().count() - 2, usize::MAX)
                == part(name, name.chars().count() - 2, usize::MAX)
            && !name.contains(part(other, 0, 2))
            && !other.contains(part(name, 0, 2))
            && !text.contains(name)
            && !head.contains(other)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_pass_byte_range_matches_unicode_scalar_slices() {
        let samples = ["", "abcdef", "甲📚乙，丙丁", "🧭编号ＡＢ-２４"];
        for s in samples {
            let chars: Vec<char> = s.chars().collect();
            for start in 0..=chars.len() + 2 {
                for end in 0..=chars.len() + 2 {
                    let expected: String = if start >= end || start >= chars.len() {
                        String::new()
                    } else {
                        chars[start..end.min(chars.len())].iter().collect()
                    };
                    assert_eq!(part(s, start, end), expected);
                }
            }
        }
    }

    #[test]
    fn han_bigrams_tuple_pairs_cover_adjacent_and_skipped_distances() {
        assert_eq!(
            han_bigrams("甲乙丙丁", false),
            HashSet::from([('甲', '乙'), ('乙', '丙'), ('丙', '丁')])
        );
        assert_eq!(
            han_bigrams("甲乙丙丁", true),
            HashSet::from([('甲', '丙'), ('乙', '丁'), ('甲', '丁')])
        );
        assert_eq!(
            han_all_bigrams("甲乙丙丁"),
            HashSet::from([
                ('甲', '乙'),
                ('乙', '丙'),
                ('丙', '丁'),
                ('甲', '丙'),
                ('乙', '丁'),
                ('甲', '丁'),
            ])
        );
        assert_eq!(
            han_bigrams("甲乙,丙丁", false),
            HashSet::from([('甲', '乙'), ('丙', '丁')])
        );
        assert!(han_bigrams("abc 123", false).is_empty());
    }
}
