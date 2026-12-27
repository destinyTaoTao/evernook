//! A relative date belongs to the source's recorded local calendar. A missing
//! UTC offset or conflicting dates leave the wording untouched.
use chrono::{DateTime, Datelike, Duration, NaiveDate};
use evernook_storage::Result;
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)大?前天|昨天|昨日|今天|今日|明天|明日|大?后天|[上本这下](?:周|星期)[一二三四五六日天]|\b(?:yesterday|today|tomorrow)\b").unwrap()
});
static WRITTEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d{4}[-/.年]\d{1,2}[-/.月]\d{1,2}日?").unwrap());

fn written(text: &str) -> impl Iterator<Item = &str> {
    WRITTEN
        .find_iter(text)
        .filter(|m| {
            !text[..m.start()].ends_with(|c: char| c.is_numeric())
                && !text[m.end()..].starts_with(|c: char| c.is_numeric())
        })
        .map(|m| m.as_str())
}
fn relative(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    RELATIVE.find_iter(text).filter(|m| {
        !(m.as_str().contains("星期") || m.as_str().contains('周'))
            || !text[..m.start()].ends_with(['上', '下'])
    })
}
fn resolve(token: &str, local_at: &str) -> Option<String> {
    let day = DateTime::parse_from_rfc3339(local_at).ok()?.date_naive();
    let days = match token {
        "大前天" => -3,
        "前天" => -2,
        "昨天" | "昨日" | "yesterday" => -1,
        "今天" | "今日" | "today" => 0,
        "明天" | "明日" | "tomorrow" => 1,
        "后天" => 2,
        "大后天" => 3,
        _ => {
            let week = match token.chars().next()? {
                '上' => -1,
                '下' => 1,
                '本' | '这' => 0,
                _ => return None,
            };
            let last = token.chars().last()?;
            let target = "一二三四五六日天".chars().position(|c| c == last)?.min(6) as i64;
            week * 7 + target - i64::from(day.weekday().num_days_from_monday())
        }
    };
    let resolved: NaiveDate = day.checked_add_signed(Duration::days(days))?;
    (1..=9999)
        .contains(&resolved.year())
        .then(|| resolved.to_string())
}

pub fn anchor<'a>(text: &str, quotes: impl Iterator<Item = (&'a str, &'a str)>) -> Result<String> {
    let mut quoted = HashSet::new();
    let mut by_token: HashMap<String, HashSet<Option<String>>> = HashMap::new();
    for (quote, local_at) in quotes {
        quoted.extend(written(quote));
        for word in relative(quote) {
            let token = word.as_str().to_lowercase();
            let date = resolve(&token, local_at);
            by_token.entry(token).or_default().insert(date);
        }
    }
    let supported: HashSet<_> = by_token
        .values()
        .flatten()
        .map(Option::as_deref)
        .chain(quoted.iter().copied().map(Some))
        .collect();
    for date in written(text) {
        if !quoted.contains(date) && (supported.len() != 1 || !supported.contains(&Some(date))) {
            return Err("unsupported_dream_date".into());
        }
    }
    let mut result = String::new();
    let mut last = 0;
    for word in relative(text) {
        result.push_str(&text[last..word.start()]);
        let unique = by_token
            .get(&word.as_str().to_lowercase())
            .filter(|set| set.len() == 1)
            .and_then(|set| set.iter().next())
            .and_then(Option::as_deref);
        result.push_str(unique.unwrap_or_else(|| word.as_str()));
        last = word.end();
    }
    result.push_str(&text[last..]);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anchored_dates_use_only_unambiguous_citations() -> Result<()> {
        let first = ("下周一交接，明天检查记录", "2026-01-01T00:01:00+14:00");
        assert_eq!(
            anchor("下周一交接，明天检查", [first].into_iter())?,
            "2026-01-05交接，2026-01-02检查"
        );
        for second in ["", "2025-12-31T23:59:00-10:00"] {
            let sources = [first, ("明天记录", second)];
            assert_eq!(anchor("明天记录", sources.into_iter())?, "明天记录");
            assert!(anchor("2026-01-02取样", sources.into_iter()).is_err());
        }
        let yesterday = ("昨天校对", "2026-01-01T00:30:00+14:00");
        assert!(anchor("2026-01-01校对", [yesterday].into_iter()).is_err());
        assert_eq!(
            anchor("2025-12-31校对", [yesterday].into_iter())?,
            "2025-12-31校对"
        );
        Ok(())
    }
}
