//! Deterministic temporal & intent query router and temporal retrieval lane
//! (zero LLM calls). Extracts explicit dates/ranges and relative expressions
//! against the ledger's local calendar (`evidence_clock`, falling back to local
//! system offset) and converts them to canonical UTC `[start, end)` intervals.
use super::{Lane, LaneOutput, RetrievalContext, Retriever, ScoredTemporal};
use crate::{
    codes::Codes,
    record::Record,
    text::{masked_spans, prior_codes},
};
use chrono::{
    DateTime, Datelike, Duration, FixedOffset, Local, NaiveDate, SecondsFormat, TimeZone,
};
use evernook_storage::{
    Result,
    lexical::{normalize, query_grams},
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;
use std::ops::Range;

const MAX_TEMPORAL_RESULTS: usize = 32;

/// High-level deterministic routing intent for a recall query.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueryIntent {
    General,
    ExactLookup,
    Temporal,
    TemporalLookup,
}

/// Canonical UTC half-open interval `[start, end)` derived from a temporal cue
/// resolved against the ledger's local calendar.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TemporalWindow {
    pub start: String,
    pub end: String,
    pub kind: &'static str,
}

/// Deterministic query routing decision combining exact-lookup cues and
/// optional temporal window extraction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueryRoute {
    pub intent: QueryIntent,
    pub temporal: Option<TemporalWindow>,
    pub exact: bool,
}

/// Determine the ledger's local calendar anchor at `utc_at` using the latest
/// visible `evidence_clock.local_at` offset (strictly filtered by `ceiling`
/// and `exclude`), falling back to the local OS timezone offset when no
/// recorded calendar offset is visible.
pub(crate) fn ledger_local_anchor(
    db: &Connection,
    utc_at: &str,
    ceiling: i64,
    exclude: Option<&str>,
) -> Result<DateTime<FixedOffset>> {
    let utc = DateTime::parse_from_rfc3339(utc_at)
        .map_err(|_| "invalid_timestamp")?
        .to_utc();
    let local_at: Option<String> = db
        .prepare_cached(
            "SELECT c.local_at FROM evidence_clock c
             JOIN evidence e ON e.id = c.evidence
             WHERE e.hidden = 0 AND e.privacy <= ?1 AND e.id IS NOT ?2
             ORDER BY e.recorded DESC, e.rowid DESC LIMIT 1",
        )?
        .query_row(params![ceiling, exclude], |r| r.get(0))
        .optional()?;
    let offset = local_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| *dt.offset())
        .unwrap_or_else(|| *utc.with_timezone(&Local).offset());
    Ok(utc.with_timezone(&offset))
}

fn day_window(
    start_day: NaiveDate,
    end_day_exclusive: NaiveDate,
    offset: FixedOffset,
    kind: &'static str,
) -> Option<TemporalWindow> {
    if end_day_exclusive <= start_day {
        return None;
    }
    let start_naive = start_day.and_hms_opt(0, 0, 0)?;
    let end_naive = end_day_exclusive.and_hms_opt(0, 0, 0)?;
    let start_utc = offset.from_local_datetime(&start_naive).single()?.to_utc();
    let end_utc = offset.from_local_datetime(&end_naive).single()?.to_utc();
    Some(TemporalWindow {
        start: start_utc.to_rfc3339_opts(SecondsFormat::Micros, false),
        end: end_utc.to_rfc3339_opts(SecondsFormat::Micros, false),
        kind,
    })
}

fn next_month_first(year: i32, month: u32) -> Option<NaiveDate> {
    if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    }
}

fn prev_month_first(year: i32, month: u32) -> Option<NaiveDate> {
    if month == 1 {
        NaiveDate::from_ymd_opt(year - 1, 12, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month - 1, 1)
    }
}

fn valid_year(y: i32) -> bool {
    (1970..=2100).contains(&y)
}

fn resolve_month_only_year(anchor: NaiveDate, month: u32) -> i32 {
    if month <= anchor.month() || (month - anchor.month()) <= 2 {
        anchor.year()
    } else {
        anchor.year() - 1
    }
}

fn resolve_month_day_year(anchor: NaiveDate, month: u32, day: u32) -> Option<NaiveDate> {
    let cur = NaiveDate::from_ymd_opt(anchor.year(), month, day);
    if let Some(d) = cur {
        if d <= anchor + Duration::days(90) {
            return Some(d);
        }
        return NaiveDate::from_ymd_opt(anchor.year() - 1, month, day).or(Some(d));
    }
    NaiveDate::from_ymd_opt(anchor.year() - 1, month, day)
}

fn parse_en_month(raw: &str) -> Option<u32> {
    match raw.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_zh_month(raw: &str) -> Option<u32> {
    if let Ok(n) = raw.parse::<u32>() {
        return (1..=12).contains(&n).then_some(n);
    }
    match raw {
        "一" | "正" => Some(1),
        "二" => Some(2),
        "三" => Some(3),
        "四" => Some(4),
        "五" => Some(5),
        "六" => Some(6),
        "七" => Some(7),
        "八" => Some(8),
        "九" => Some(9),
        "十" => Some(10),
        "十一" => Some(11),
        "十二" | "腊" => Some(12),
        _ => None,
    }
}

fn parse_small_count(raw: &str) -> Option<i64> {
    if let Ok(n) = raw.parse::<i64>() {
        return (1..=366).contains(&n).then_some(n);
    }
    match raw.to_ascii_lowercase().as_str() {
        "一" | "one" => Some(1),
        "二" | "两" | "two" => Some(2),
        "三" | "three" => Some(3),
        "四" | "four" => Some(4),
        "五" | "five" => Some(5),
        "六" | "six" => Some(6),
        "七" | "seven" => Some(7),
        "八" | "eight" => Some(8),
        "九" | "nine" => Some(9),
        "十" | "ten" => Some(10),
        "十四" | "fourteen" => Some(14),
        "三十" | "thirty" => Some(30),
        _ => None,
    }
}

fn parse_en_weekday(raw: &str) -> Option<i64> {
    match raw.to_ascii_lowercase().as_str() {
        "mon" | "monday" => Some(0),
        "tue" | "tues" | "tuesday" => Some(1),
        "wed" | "wednesday" => Some(2),
        "thu" | "thur" | "thurs" | "thursday" => Some(3),
        "fri" | "friday" => Some(4),
        "sat" | "saturday" => Some(5),
        "sun" | "sunday" => Some(6),
        _ => None,
    }
}

fn parse_en_endpoint(raw: &str, anchor: NaiveDate, end_inclusive: bool) -> Option<NaiveDate> {
    let s = raw.trim();
    if let Some(cap) = re!(r"^(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})$").captures(s) {
        let y: i32 = cap[1].parse().ok()?;
        let m: u32 = cap[2].parse().ok()?;
        let d: u32 = cap[3].parse().ok()?;
        if !valid_year(y) {
            return None;
        }
        let date = NaiveDate::from_ymd_opt(y, m, d)?;
        return if end_inclusive {
            date.succ_opt()
        } else {
            Some(date)
        };
    }
    if let Some(cap) = re!(r"^(\d{4})[-/.](\d{1,2})$").captures(s) {
        let y: i32 = cap[1].parse().ok()?;
        let m: u32 = cap[2].parse().ok()?;
        if !valid_year(y) || !(1..=12).contains(&m) {
            return None;
        }
        return if end_inclusive {
            next_month_first(y, m)
        } else {
            NaiveDate::from_ymd_opt(y, m, 1)
        };
    }
    if let Some(cap) =
        re!(r"(?i)^([a-z]{3,9})\s+(\d{1,2})(?:st|nd|rd|th)?(?:,?\s*(\d{4}))?$").captures(s)
    {
        let m = parse_en_month(&cap[1])?;
        let d: u32 = cap[2].parse().ok()?;
        let date = if let Some(ym) = cap.get(3) {
            let y: i32 = ym.as_str().parse().ok()?;
            if !valid_year(y) {
                return None;
            }
            NaiveDate::from_ymd_opt(y, m, d)?
        } else {
            resolve_month_day_year(anchor, m, d)?
        };
        return if end_inclusive {
            date.succ_opt()
        } else {
            Some(date)
        };
    }
    if let Some(cap) = re!(r"(?i)^([a-z]{3,9})(?:\s+(\d{4}))?$").captures(s) {
        let m = parse_en_month(&cap[1])?;
        let y = if let Some(ym) = cap.get(2) {
            let y: i32 = ym.as_str().parse().ok()?;
            if !valid_year(y) {
                return None;
            }
            y
        } else {
            resolve_month_only_year(anchor, m)
        };
        return if end_inclusive {
            next_month_first(y, m)
        } else {
            NaiveDate::from_ymd_opt(y, m, 1)
        };
    }
    None
}

fn ignored_spans(query: &str) -> Vec<Range<usize>> {
    let mut spans = masked_spans(query);
    let codes = prior_codes(&normalize(query));
    if !codes.is_empty() {
        for m in
            re!(r"[A-Za-z0-9Ａ-Ｚａ-ｚ０-９][A-Za-z0-9Ａ-Ｚａ-ｚ０-９_‐－-]{1,31}").find_iter(query)
        {
            let canon = normalize(m.as_str()).replace('‐', "-");
            if codes.contains(&canon) {
                spans.push(m.range());
            }
        }
    }
    spans
}

fn overlaps(range: &Range<usize>, blocked: &[Range<usize>]) -> bool {
    blocked
        .iter()
        .any(|b| b.start < range.end && b.end > range.start)
}

fn ascii_boundary_ok(text: &str, range: &Range<usize>) -> bool {
    let left_ok = !text[..range.start]
        .bytes()
        .last()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'/');
    let right_ok = !text[range.end..]
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'/');
    left_ok && right_ok
}

/// Cheap pre-check so queries without any temporal token skip compiling and
/// running all 20 temporal `LazyLock<Regex>` automata (saving ~5 MiB private
/// commit / Working Set on cold core processes).
fn may_have_temporal_cue(s: &str) -> bool {
    if s.bytes().any(|b| b.is_ascii_digit()) {
        return true;
    }
    if s.contains([
        '年', '月', '日', '号', '天', '周', '期', '昨', '今', '明', '前', '后', '去', '近', '过',
    ]) {
        return true;
    }
    if s.bytes().any(|b| b.is_ascii_alphabetic()) {
        let lower = s.to_ascii_lowercase();
        for kw in [
            "between",
            "from",
            "last",
            "past",
            "this",
            "next",
            "today",
            "yesterday",
            "tomorrow",
            "in ",
            "during ",
            "for ",
            "of ",
            "since ",
            "jan",
            "feb",
            "mar",
            "apr",
            "may",
            "jun",
            "jul",
            "aug",
            "sep",
            "oct",
            "nov",
            "dec",
            "mon",
            "tue",
            "wed",
            "thu",
            "fri",
            "sat",
            "sun",
        ] {
            if lower.contains(kw) {
                return true;
            }
        }
    }
    false
}

/// Deterministically parse an explicit date/range or relative temporal cue from
/// `query` against the local calendar instant `anchor`. Returns `None` when the
/// query carries no unambiguous temporal cue.
pub fn parse_temporal_window(query: &str, anchor: DateTime<FixedOffset>) -> Option<TemporalWindow> {
    let trimmed = query.trim();
    if trimmed.is_empty() || !may_have_temporal_cue(trimmed) {
        return None;
    }
    let has_digit = trimmed.bytes().any(|b| b.is_ascii_digit());
    let has_ascii_alpha = trimmed.bytes().any(|b| b.is_ascii_alphabetic());
    let has_zh_date = trimmed.contains(['年', '月', '日', '号']);
    let mut blocked = ignored_spans(trimmed);
    let offset = *anchor.offset();
    let today = anchor.date_naive();

    // 1. Explicit ISO/slash/dot date or year-month ranges.
    if has_digit && trimmed.contains(['-', '/', '.']) {
        for cap in re!(
            r"(?P<y1>\d{4})[-/.](?P<m1>\d{1,2})(?:[-/.](?P<d1>\d{1,2}))?\s*(?:\.\.|~|～|—|–|\s+-\s+|\s+(?i:to)\s+|到|至)\s*(?:(?P<y2>\d{4})[-/.])?(?P<m2>\d{1,2})(?:[-/.](?P<d2>\d{1,2}))?"
        )
        .captures_iter(trimmed)
        {
            let Some(full) = cap.get(0) else {
                continue;
            };
            if !ascii_boundary_ok(trimmed, &full.range()) {
                continue;
            }
            let (Ok(y1), Ok(m1), Ok(m2)) = (
                cap["y1"].parse::<i32>(),
                cap["m1"].parse::<u32>(),
                cap["m2"].parse::<u32>(),
            ) else {
                continue;
            };
            let d1: Option<u32> = cap.name("d1").and_then(|m| m.as_str().parse().ok());
            let y2: i32 = cap
                .name("y2")
                .and_then(|m| m.as_str().parse().ok())
                .unwrap_or(y1);
            let d2: Option<u32> = cap.name("d2").and_then(|m| m.as_str().parse().ok());
            if !valid_year(y1) || !valid_year(y2) || !(1..=12).contains(&m2) {
                blocked.push(full.range());
                continue;
            }
            // Validate calendar dates before checking `blocked` so an invalid
            // ISO date (which `masked_spans` may tag as a phone number) still
            // suppresses the entire malformed range rather than leaking its
            // second endpoint into Rule 2.
            let Some(start) = NaiveDate::from_ymd_opt(y1, m1, d1.unwrap_or(1)) else {
                blocked.push(full.range());
                continue;
            };
            let Some(end) = (match d2 {
                Some(day) => NaiveDate::from_ymd_opt(y2, m2, day).and_then(|d| d.succ_opt()),
                None => next_month_first(y2, m2),
            }) else {
                blocked.push(full.range());
                continue;
            };
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            if let Some(w) = day_window(start, end, offset, "explicit_range") {
                return Some(w);
            }
            blocked.push(full.range());
        }
    }

    // 1b. Chinese explicit date/month ranges (`2026年1月到3月`, `2026年3月1日到3月15日`, `2026年3月1日至15日`).
    if has_digit && trimmed.contains('年') && trimmed.contains('月') {
        for cap in re!(
            r"(?P<y1>\d{4})年(?P<m1>\d{1,2})月(?:(?P<d1>\d{1,2})[日号]?)?\s*(?:到|至|~|～|—|–)\s*(?:(?P<y2>\d{4})年)?(?:(?P<m2>\d{1,2})月)?(?:(?P<d2>\d{1,2})[日号]?)?"
        )
        .captures_iter(trimmed)
        {
            let Some(full) = cap.get(0) else {
                continue;
            };
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let (Ok(y1), Ok(m1)) = (cap["y1"].parse::<i32>(), cap["m1"].parse::<u32>()) else {
                continue;
            };
            let d1: Option<u32> = cap.name("d1").and_then(|m| m.as_str().parse().ok());
            let y2: i32 = cap
                .name("y2")
                .and_then(|m| m.as_str().parse().ok())
                .unwrap_or(y1);
            let m2: Option<u32> = cap.name("m2").and_then(|m| m.as_str().parse().ok());
            let d2: Option<u32> = cap.name("d2").and_then(|m| m.as_str().parse().ok());
            if m2.is_none() && d2.is_none() {
                continue;
            }
            let end_month = m2.unwrap_or(m1);
            if !valid_year(y1) || !valid_year(y2) || !(1..=12).contains(&end_month) {
                blocked.push(full.range());
                continue;
            }
            let Some(start) = NaiveDate::from_ymd_opt(y1, m1, d1.unwrap_or(1)) else {
                blocked.push(full.range());
                continue;
            };
            let Some(end) = (match d2 {
                Some(day) => NaiveDate::from_ymd_opt(y2, end_month, day).and_then(|d| d.succ_opt()),
                None => next_month_first(y2, end_month),
            }) else {
                blocked.push(full.range());
                continue;
            };
            if let Some(w) = day_window(start, end, offset, "explicit_range") {
                return Some(w);
            }
            blocked.push(full.range());
        }
    }

    // 1c. Chinese month-day ranges without year (`3月1日到3月15日`, `3月1日至15日`).
    if has_digit && trimmed.contains('月') {
        for cap in re!(
            r"(?P<m1>\d{1,2})月(?P<d1>\d{1,2})[日号]?\s*(?:到|至|~|～|—|–)\s*(?:(?P<m2>\d{1,2})月)?(?P<d2>\d{1,2})[日号]?"
        )
        .captures_iter(trimmed)
        {
            let Some(full) = cap.get(0) else {
                continue;
            };
            if overlaps(&full.range(), &blocked)
                || trimmed[..full.start()].ends_with(|c: char| c.is_ascii_digit())
            {
                continue;
            }
            let (Ok(m1), Ok(d1), Ok(d2)) = (
                cap["m1"].parse::<u32>(),
                cap["d1"].parse::<u32>(),
                cap["d2"].parse::<u32>(),
            ) else {
                continue;
            };
            let m2: u32 = cap
                .name("m2")
                .and_then(|m| m.as_str().parse().ok())
                .unwrap_or(m1);
            let Some(start) = resolve_month_day_year(today, m1, d1) else {
                blocked.push(full.range());
                continue;
            };
            let end_year = if (m2, d2) < (m1, d1) {
                start.year() + 1
            } else {
                start.year()
            };
            let Some(end) = NaiveDate::from_ymd_opt(end_year, m2, d2).and_then(|d| d.succ_opt())
            else {
                blocked.push(full.range());
                continue;
            };
            if let Some(w) = day_window(start, end, offset, "explicit_range") {
                return Some(w);
            }
        }
    }

    // 1d. English `between <start> and <end>` / `from <start> to <end>`.
    if has_ascii_alpha {
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("between") || lower.contains("from") {
            for cap in re!(
                r"(?i)\b(?:between\s+(?P<b1>\d{4}[-/.]\d{1,2}(?:[-/.]\d{1,2})?|[a-z]{3,9}(?:\s+\d{1,2}(?:st|nd|rd|th)?)?(?:,?\s*\d{4})?)\s+and\s+(?P<b2>\d{4}[-/.]\d{1,2}(?:[-/.]\d{1,2})?|[a-z]{3,9}(?:\s+\d{1,2}(?:st|nd|rd|th)?)?(?:,?\s*\d{4})?)|from\s+(?P<f1>\d{4}[-/.]\d{1,2}(?:[-/.]\d{1,2})?|[a-z]{3,9}(?:\s+\d{1,2}(?:st|nd|rd|th)?)?(?:,?\s*\d{4})?)\s+to\s+(?P<f2>\d{4}[-/.]\d{1,2}(?:[-/.]\d{1,2})?|[a-z]{3,9}(?:\s+\d{1,2}(?:st|nd|rd|th)?)?(?:,?\s*\d{4})?))\b"
            )
            .captures_iter(trimmed)
            {
                let full = cap.get(0)?;
                let (s1, s2) = match (cap.name("b1"), cap.name("b2")) {
                    (Some(a), Some(b)) => (a.as_str(), b.as_str()),
                    _ => match (cap.name("f1"), cap.name("f2")) {
                        (Some(a), Some(b)) => (a.as_str(), b.as_str()),
                        _ => continue,
                    },
                };
                if !overlaps(&full.range(), &blocked)
                    && let Some(start) = parse_en_endpoint(s1, today, false)
                    && let Some(end) = parse_en_endpoint(s2, today, true)
                    && let Some(w) = day_window(start, end, offset, "explicit_range")
                {
                    return Some(w);
                }
                // The range regex also accepts ordinary words. Suppress both
                // endpoints only when both look like dates, so a malformed
                // date cannot make the other endpoint win over a later cue.
                if [s1, s2].iter().all(|s| {
                    s.starts_with(|c: char| c.is_ascii_digit())
                        || s.split(|c: char| !c.is_ascii_alphabetic())
                            .next()
                            .and_then(parse_en_month)
                            .is_some()
                }) {
                    blocked.push(full.range());
                }
            }
        }
    }

    // 2. Explicit full dates (`YYYY-MM-DD`, `YYYY/MM/DD`, `YYYY.MM.DD`, `YYYY年M月D日`).
    if has_digit && trimmed.contains(['-', '/', '.']) {
        for cap in re!(r"(?P<y>\d{4})[-/.](?P<m>\d{1,2})[-/.](?P<d>\d{1,2})").captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) || !ascii_boundary_ok(trimmed, &full.range()) {
                continue;
            }
            let y: i32 = cap["y"].parse().ok()?;
            let m: u32 = cap["m"].parse().ok()?;
            let d: u32 = cap["d"].parse().ok()?;
            if !valid_year(y) {
                continue;
            }
            if let Some(day) = NaiveDate::from_ymd_opt(y, m, d)
                && let Some(next) = day.succ_opt()
                && let Some(w) = day_window(day, next, offset, "explicit_date")
            {
                return Some(w);
            }
            // A malformed dotted date is not a valid month prefix.
            blocked.push(full.range());
        }
    }
    if has_digit && trimmed.contains('年') && trimmed.contains('月') {
        for cap in
            re!(r"(?P<y>\d{4})年(?P<m>\d{1,2})月(?P<d>\d{1,2})[日号]?").captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let y: i32 = cap["y"].parse().ok()?;
            let m: u32 = cap["m"].parse().ok()?;
            let d: u32 = cap["d"].parse().ok()?;
            if valid_year(y)
                && let Some(day) = NaiveDate::from_ymd_opt(y, m, d)
                && let Some(next) = day.succ_opt()
                && let Some(w) = day_window(day, next, offset, "explicit_date")
            {
                return Some(w);
            }
        }
    }
    if has_ascii_alpha && has_digit {
        for cap in re!(
            r"(?i)\b(?P<m>january|february|march|april|may|june|july|august|september|october|november|december|jan|feb|mar|apr|jun|jul|aug|sep|sept|oct|nov|dec)\s+(?P<d>\d{1,2})(?:st|nd|rd|th)?(?:,?\s*(?P<y>\d{4}))?\b"
        )
        .captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let Some(m) = parse_en_month(&cap["m"]) else {
                continue;
            };
            let d: u32 = cap["d"].parse().ok()?;
            let day = if let Some(ym) = cap.name("y") {
                let y: i32 = ym.as_str().parse().ok()?;
                if !valid_year(y) {
                    continue;
                }
                NaiveDate::from_ymd_opt(y, m, d)
            } else {
                resolve_month_day_year(today, m, d)
            };
            if let Some(day) = day
                && let Some(next) = day.succ_opt()
                && let Some(w) = day_window(day, next, offset, "explicit_date")
            {
                return Some(w);
            }
        }
    }
    if has_digit && trimmed.contains('月') && trimmed.contains(['日', '号']) {
        for cap in re!(r"(?P<m>\d{1,2})月(?P<d>\d{1,2})[日号]").captures_iter(trimmed) {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked)
                || trimmed[..full.start()].ends_with(|c: char| c.is_ascii_digit())
            {
                continue;
            }
            let m: u32 = cap["m"].parse().ok()?;
            let d: u32 = cap["d"].parse().ok()?;
            if let Some(day) = resolve_month_day_year(today, m, d)
                && let Some(next) = day.succ_opt()
                && let Some(w) = day_window(day, next, offset, "explicit_date")
            {
                return Some(w);
            }
        }
    }

    // 3. Explicit year-month (`YYYY-MM`, `YYYY年M月`, `March 2026`).
    if has_digit && trimmed.contains(['-', '/', '.']) {
        for cap in re!(r"(?P<y>\d{4})[-/.](?P<m>\d{1,2})").captures_iter(trimmed) {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) || !ascii_boundary_ok(trimmed, &full.range()) {
                continue;
            }
            let y: i32 = cap["y"].parse().ok()?;
            let m: u32 = cap["m"].parse().ok()?;
            if valid_year(y)
                && (1..=12).contains(&m)
                && let Some(start) = NaiveDate::from_ymd_opt(y, m, 1)
                && let Some(end) = next_month_first(y, m)
                && let Some(w) = day_window(start, end, offset, "explicit_month")
            {
                return Some(w);
            }
        }
    }
    if has_digit && trimmed.contains('年') && trimmed.contains('月') {
        for cap in re!(r"(?P<y>\d{4})年(?P<m>\d{1,2})月").captures_iter(trimmed) {
            let Some(full) = cap.get(0) else {
                continue;
            };
            if overlaps(&full.range(), &blocked)
                || re!(r"^\d{1,2}[日号]").is_match(&trimmed[full.end()..])
            {
                continue;
            }
            let (Ok(y), Ok(m)) = (cap["y"].parse::<i32>(), cap["m"].parse::<u32>()) else {
                continue;
            };
            if valid_year(y)
                && (1..=12).contains(&m)
                && let Some(start) = NaiveDate::from_ymd_opt(y, m, 1)
                && let Some(end) = next_month_first(y, m)
                && let Some(w) = day_window(start, end, offset, "explicit_month")
            {
                return Some(w);
            }
        }
    }
    if has_ascii_alpha && has_digit {
        for cap in re!(
            r"(?i)\b(?P<m>january|february|march|april|may|june|july|august|september|october|november|december|jan|feb|mar|apr|jun|jul|aug|sep|sept|oct|nov|dec),?\s+(?P<y>\d{4})\b"
        )
        .captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let Some(m) = parse_en_month(&cap["m"]) else {
                continue;
            };
            let y: i32 = cap["y"].parse().ok()?;
            if valid_year(y)
                && let Some(start) = NaiveDate::from_ymd_opt(y, m, 1)
                && let Some(end) = next_month_first(y, m)
                && let Some(w) = day_window(start, end, offset, "explicit_month")
            {
                return Some(w);
            }
        }
    }

    // 4. Relative rolling windows (`最近7天`, `过去三天`, `past 7 days`, `last 2 weeks`).
    if trimmed.contains(['近', '过']) {
        for cap in re!(r"(?:最近|近|过去)\s*(?P<n>\d{1,3}|[一二两三四五六七八九十]+)\s*(?P<unit>天|日|周|星期|个月|月)")
            .captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let Some(n) = parse_small_count(&cap["n"]) else {
                continue;
            };
            let days = match &cap["unit"] {
                "天" | "日" => n,
                "周" | "星期" => n.saturating_mul(7),
                "个月" | "月" => n.saturating_mul(30),
                _ => continue,
            }
            .clamp(1, 366);
            let start = today - Duration::days(days - 1);
            let end = today.succ_opt()?;
            if let Some(w) = day_window(start, end, offset, "relative_rolling") {
                return Some(w);
            }
        }
    }
    if has_ascii_alpha {
        for cap in re!(
            r"(?i)\b(?:last|past)\s+(?P<n>\d{1,3}|one|two|three|four|five|six|seven|eight|nine|ten|fourteen|thirty)\s+(?P<unit>days?|weeks?|months?)\b"
        )
        .captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let Some(n) = parse_small_count(&cap["n"]) else {
                continue;
            };
            let unit = cap["unit"].to_ascii_lowercase();
            let days = if unit.starts_with("day") {
                n
            } else if unit.starts_with("week") {
                n.saturating_mul(7)
            } else {
                n.saturating_mul(30)
            }
            .clamp(1, 366);
            let start = today - Duration::days(days - 1);
            let end = today.succ_opt()?;
            if let Some(w) = day_window(start, end, offset, "relative_rolling") {
                return Some(w);
            }
        }
    }

    // 5. Relative specific weekday (`上周三`, `last Friday`, `本周一`).
    if trimmed.contains(['周', '期']) {
        for cap in
            re!(r"(?P<rel>上|本|这|下)(?:周|星期)(?P<wd>[一二三四五六日天])").captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) || trimmed[..full.start()].ends_with(['上', '下'])
            {
                continue;
            }
            let week_shift = match &cap["rel"] {
                "上" => -1i64,
                "本" | "这" => 0,
                "下" => 1,
                _ => continue,
            };
            let target_wd = "一二三四五六日天"
                .chars()
                .position(|c| cap["wd"].starts_with(c))?
                .min(6) as i64;
            let monday = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
            let day = monday + Duration::days(week_shift * 7 + target_wd);
            if let Some(next) = day.succ_opt()
                && let Some(w) = day_window(day, next, offset, "relative_weekday")
            {
                return Some(w);
            }
        }
    }
    if has_ascii_alpha {
        for cap in re!(
            r"(?i)\b(?P<rel>last|this|next)\s+(?P<wd>monday|tuesday|wednesday|thursday|friday|saturday|sunday|mon|tue|tues|wed|thu|thur|thurs|fri|sat|sun)\b"
        )
        .captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let week_shift = match cap["rel"].to_ascii_lowercase().as_str() {
                "last" => -1i64,
                "this" => 0,
                "next" => 1,
                _ => continue,
            };
            let Some(target_wd) = parse_en_weekday(&cap["wd"]) else {
                continue;
            };
            let monday = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
            let day = monday + Duration::days(week_shift * 7 + target_wd);
            if let Some(next) = day.succ_opt()
                && let Some(w) = day_window(day, next, offset, "relative_weekday")
            {
                return Some(w);
            }
        }
    }

    // 6. Relative days, weeks, months, years.
    if has_ascii_alpha || trimmed.contains(['天', '日', '周', '期', '月', '年']) {
        for m in re!(
            r"(?i)大前天|前天|昨天|昨日|今天|今日|明天|明日|后天|上(?:一周|周|星期)|[本这](?:一周|周|星期)|下(?:一周|周|星期)|上个月|上月|[本这]个月|本月|下个月|下月|前年|去年|今年|明年|\b(?:day before yesterday|yesterday|today|tomorrow|last week|past week|this week|next week|last month|past month|this month|next month|last year|this year|next year)\b"
        )
        .find_iter(trimmed)
        {
            if overlaps(&m.range(), &blocked) {
                continue;
            }
            let tok = m.as_str().to_ascii_lowercase();
            let (start, end, kind) = match tok.as_str() {
                "大前天" => {
                    let d = today - Duration::days(3);
                    (d, d.succ_opt()?, "relative_day")
                }
                "前天" | "day before yesterday" => {
                    let d = today - Duration::days(2);
                    (d, d.succ_opt()?, "relative_day")
                }
                "昨天" | "昨日" | "yesterday" => {
                    let d = today - Duration::days(1);
                    (d, d.succ_opt()?, "relative_day")
                }
                "今天" | "今日" | "today" => (today, today.succ_opt()?, "relative_day"),
                "明天" | "明日" | "tomorrow" => {
                    let d = today + Duration::days(1);
                    (d, d.succ_opt()?, "relative_day")
                }
                "后天" => {
                    let d = today + Duration::days(2);
                    (d, d.succ_opt()?, "relative_day")
                }
                "上周" | "上一周" | "上星期" | "last week" => {
                    let monday = today
                        - Duration::days(i64::from(today.weekday().num_days_from_monday()) + 7);
                    (monday, monday + Duration::days(7), "relative_week")
                }
                "past week" => (today - Duration::days(6), today.succ_opt()?, "relative_week"),
                "本周" | "这周" | "这一周" | "本星期" | "这星期" | "this week" => {
                    let monday =
                        today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
                    (monday, monday + Duration::days(7), "relative_week")
                }
                "下周" | "下一周" | "下星期" | "next week" => {
                    let monday =
                        today - Duration::days(i64::from(today.weekday().num_days_from_monday()))
                            + Duration::days(7);
                    (monday, monday + Duration::days(7), "relative_week")
                }
                "上个月" | "上月" | "last month" => {
                    let start = prev_month_first(today.year(), today.month())?;
                    let end = NaiveDate::from_ymd_opt(today.year(), today.month(), 1)?;
                    (start, end, "relative_month")
                }
                "past month" => (
                    today - Duration::days(29),
                    today.succ_opt()?,
                    "relative_month",
                ),
                "本月" | "这个月" | "本个月" | "this month" => {
                    let start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1)?;
                    let end = next_month_first(today.year(), today.month())?;
                    (start, end, "relative_month")
                }
                "下个月" | "下月" | "next month" => {
                    let start = next_month_first(today.year(), today.month())?;
                    let end = next_month_first(start.year(), start.month())?;
                    (start, end, "relative_month")
                }
                "前年" => (
                    NaiveDate::from_ymd_opt(today.year() - 2, 1, 1)?,
                    NaiveDate::from_ymd_opt(today.year() - 1, 1, 1)?,
                    "relative_year",
                ),
                "去年" | "last year" => (
                    NaiveDate::from_ymd_opt(today.year() - 1, 1, 1)?,
                    NaiveDate::from_ymd_opt(today.year(), 1, 1)?,
                    "relative_year",
                ),
                "今年" | "this year" => (
                    NaiveDate::from_ymd_opt(today.year(), 1, 1)?,
                    NaiveDate::from_ymd_opt(today.year() + 1, 1, 1)?,
                    "relative_year",
                ),
                "明年" | "next year" => (
                    NaiveDate::from_ymd_opt(today.year() + 1, 1, 1)?,
                    NaiveDate::from_ymd_opt(today.year() + 2, 1, 1)?,
                    "relative_year",
                ),
                _ => continue,
            };
            if let Some(w) = day_window(start, end, offset, kind) {
                return Some(w);
            }
        }
    }

    // 7. Explicit month-only (`in March`, `during Feb`, `3月`, `三月`).
    if has_ascii_alpha {
        for cap in re!(
            r"(?i)\b(?:in|during|from|for|of)\s+(?P<m>january|february|march|april|may|june|july|august|september|october|november|december|jan|feb|mar|apr|jun|jul|aug|sep|sept|oct|nov|dec)\b"
        )
        .captures_iter(trimmed)
        {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let Some(m) = parse_en_month(&cap["m"]) else {
                continue;
            };
            let y = resolve_month_only_year(today, m);
            if let Some(start) = NaiveDate::from_ymd_opt(y, m, 1)
                && let Some(end) = next_month_first(y, m)
                && let Some(w) = day_window(start, end, offset, "explicit_month")
            {
                return Some(w);
            }
        }
    }
    if has_zh_date && trimmed.contains('月') {
        for cap in re!(r"(?P<m>1[0-2]|[1-9]|十[一二]|[一二三四五六七八九十])月(?:份)?")
            .captures_iter(trimmed)
        {
            let Some(full) = cap.get(0) else {
                continue;
            };
            if overlaps(&full.range(), &blocked)
                || re!(r"^\d{1,2}[日号]").is_match(&trimmed[full.end()..])
            {
                continue;
            }
            let prefix = &trimmed[..full.start()];
            if prefix.ends_with(|c: char| {
                c.is_ascii_digit()
                    || matches!(
                        c,
                        '个' | '上' | '本' | '这' | '下' | '几' | '每' | '满' | '半' | '多' | '两'
                    )
            }) {
                continue;
            }
            let Some(m) = parse_zh_month(&cap["m"]) else {
                continue;
            };
            let y = resolve_month_only_year(today, m);
            if let Some(start) = NaiveDate::from_ymd_opt(y, m, 1)
                && let Some(end) = next_month_first(y, m)
                && let Some(w) = day_window(start, end, offset, "explicit_month")
            {
                return Some(w);
            }
        }
    }

    // 8. Explicit year-only (`2025年`, `in 2025`, `during 2026`).
    if has_digit && trimmed.contains('年') {
        for cap in re!(r"(?P<y>(?:19[7-9]\d|20\d\d|2100))年").captures_iter(trimmed) {
            let full = cap.get(0)?;
            if overlaps(&full.range(), &blocked)
                || trimmed[..full.start()].ends_with(|c: char| c.is_ascii_digit())
            {
                continue;
            }
            let y: i32 = cap["y"].parse().ok()?;
            if let Some(start) = NaiveDate::from_ymd_opt(y, 1, 1)
                && let Some(end) = NaiveDate::from_ymd_opt(y + 1, 1, 1)
                && let Some(w) = day_window(start, end, offset, "explicit_year")
            {
                return Some(w);
            }
        }
    }
    if has_ascii_alpha && has_digit {
        for cap in re!(r"(?i)\b(?P<prep>in|during|from|since)\s+(?P<y>(?:19[7-9]\d|20\d\d|2100))\b")
            .captures_iter(trimmed)
        {
            let Some(full) = cap.get(0) else {
                continue;
            };
            if overlaps(&full.range(), &blocked) {
                continue;
            }
            let suffix = &trimmed[full.end()..];
            if suffix.starts_with(['-', '/'])
                || suffix
                    .strip_prefix('.')
                    .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
            {
                continue;
            }
            let Ok(y) = cap["y"].parse::<i32>() else {
                continue;
            };
            let is_since = cap["prep"].eq_ignore_ascii_case("since");
            if let Some(start) = NaiveDate::from_ymd_opt(y, 1, 1) {
                let (end, kind) = if is_since {
                    (today.succ_opt(), "explicit_range")
                } else {
                    (NaiveDate::from_ymd_opt(y + 1, 1, 1), "explicit_year")
                };
                if let Some(end) = end
                    && let Some(w) = day_window(start, end, offset, kind)
                {
                    return Some(w);
                }
            }
        }
    }

    None
}

/// Deterministic query router classifying exact-lookup vs temporal intent
/// against `anchor` (zero LLM calls).
pub(crate) fn route_query(
    query: &str,
    codes: &Codes,
    anchor: DateTime<FixedOffset>,
    skip_temporal: bool,
) -> QueryRoute {
    let exact = !codes.all.is_empty()
        || re!(
            r"编号|原话|逐字|原文|金额|预算|日期|几号|多少钱|\b(?:serial|identifier|verbatim|amount|date|budget)\b"
        )
        .is_match(&normalize(query));
    let temporal = if skip_temporal {
        None
    } else {
        parse_temporal_window(query, anchor)
    };
    let intent = match (exact, temporal.is_some()) {
        (true, true) => QueryIntent::TemporalLookup,
        (true, false) => QueryIntent::ExactLookup,
        (false, true) => QueryIntent::Temporal,
        (false, false) => QueryIntent::General,
    };
    QueryRoute {
        intent,
        temporal,
        exact,
    }
}

pub(crate) struct TemporalRetriever;

impl Retriever for TemporalRetriever {
    fn lane(&self) -> Lane {
        Lane::Temporal
    }

    fn retrieve(&self, ctx: &RetrievalContext<'_>) -> Result<LaneOutput> {
        let Some(window) = ctx.temporal else {
            return Ok(LaneOutput::Temporal(Vec::new()));
        };
        let scope = ctx.scope;
        let mut stmt = scope.db.prepare_cached(
            "SELECT m.id, m.kind, m.slot, m.seq,
                CASE
                    WHEN (m.valid >= ?2 AND m.valid < ?3) THEN 2
                    WHEN EXISTS (
                        SELECT 1 FROM refs r JOIN evidence e ON e.id = r.evidence
                        WHERE r.memory = m.id AND e.hidden = 0 AND e.privacy <= ?1
                          AND e.id IS NOT ?4
                          AND e.occurred >= ?2 AND e.occurred < ?3
                    ) THEN 2
                    ELSE 1
                END AS precision
             FROM memories m
             WHERE m.state = 'active' AND m.privacy <= ?1
               AND m.kind IN ('episode','fact','experience','insight')
               AND (
                   (m.valid >= ?2 AND m.valid < ?3)
                   OR (m.decided >= ?2 AND m.decided < ?3)
                   OR EXISTS (
                       SELECT 1 FROM refs r JOIN evidence e ON e.id = r.evidence
                       WHERE r.memory = m.id AND e.hidden = 0 AND e.privacy <= ?1
                         AND e.id IS NOT ?4
                         AND e.occurred >= ?2 AND e.occurred < ?3
                   )
               )
             ORDER BY precision DESC, m.valid DESC, m.seq DESC
             LIMIT 96",
        )?;
        let raw_rows: Vec<(String, String, String, i64)> = stmt
            .query_map(
                params![scope.ceiling, &window.start, &window.end, scope.exclude],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(4)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        if raw_rows.is_empty() {
            return Ok(LaneOutput::Temporal(Vec::new()));
        }

        let query_terms: Vec<String> = query_grams(ctx.query);
        let mut seen = HashSet::new();
        let mut scored: Vec<(f64, Record)> = Vec::new();
        for (id, kind, slot, precision) in raw_rows {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(head) = scope.current(&kind, &slot)? else {
                continue;
            };
            if head.id != id {
                continue;
            }
            let norm_body = normalize(&head.body);
            let overlap = if query_terms.is_empty() {
                0.0
            } else {
                let matched = query_terms
                    .iter()
                    .filter(|term| norm_body.contains(term.as_str()))
                    .count();
                matched as f64 / query_terms.len() as f64
            };
            let score = (precision as f64) + overlap * 2.0;
            scored.push((score, head));
        }

        scored.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| b.1.valid.cmp(&a.1.valid))
                .then_with(|| b.1.seq.cmp(&a.1.seq))
                .then_with(|| a.1.id.cmp(&b.1.id))
        });
        scored.truncate(MAX_TEMPORAL_RESULTS);
        Ok(LaneOutput::Temporal(
            scored
                .into_iter()
                .map(|(score, record)| ScoredTemporal { record, score })
                .collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anchor(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    #[test]
    fn parses_chinese_and_english_relative_dates_against_local_calendar() {
        // 2026-04-15 is Wednesday in +08:00 (2026-04-14T16:00:00Z .. 2026-04-15T16:00:00Z).
        let now_cn = anchor("2026-04-15T00:30:00+08:00");
        let today = parse_temporal_window("今天记录了什么？", now_cn).unwrap();
        assert_eq!(today.start, "2026-04-14T16:00:00.000000+00:00");
        assert_eq!(today.end, "2026-04-15T16:00:00.000000+00:00");

        let yest = parse_temporal_window("what did I say yesterday?", now_cn).unwrap();
        assert_eq!(yest.start, "2026-04-13T16:00:00.000000+00:00");
        assert_eq!(yest.end, "2026-04-14T16:00:00.000000+00:00");

        // Last week (Mon 2026-04-06 .. Mon 2026-04-13 in +08:00).
        let last_wk = parse_temporal_window("上周的会议纪要", now_cn).unwrap();
        assert_eq!(last_wk.start, "2026-04-05T16:00:00.000000+00:00");
        assert_eq!(last_wk.end, "2026-04-12T16:00:00.000000+00:00");
        assert_eq!(
            parse_temporal_window("notes from last week", now_cn).unwrap(),
            last_wk
        );

        // Last month (March 2026 in +08:00).
        let last_mo = parse_temporal_window("上个月的安排", now_cn).unwrap();
        assert_eq!(last_mo.start, "2026-02-28T16:00:00.000000+00:00");
        assert_eq!(last_mo.end, "2026-03-31T16:00:00.000000+00:00");
        let in_mar = parse_temporal_window("what happened in March?", now_cn).unwrap();
        assert_eq!((in_mar.start, in_mar.end), (last_mo.start, last_mo.end));

        // Last year (2025 in +08:00).
        let last_yr = parse_temporal_window("去年的旅行计划", now_cn).unwrap();
        assert_eq!(last_yr.start, "2024-12-31T16:00:00.000000+00:00");
        assert_eq!(last_yr.end, "2025-12-31T16:00:00.000000+00:00");

        // Rolling window (past 7 days = 2026-04-09 .. 2026-04-16 in +08:00).
        let rolling = parse_temporal_window("最近7天的任务", now_cn).unwrap();
        assert_eq!(rolling.start, "2026-04-08T16:00:00.000000+00:00");
        assert_eq!(rolling.end, "2026-04-15T16:00:00.000000+00:00");
        assert_eq!(
            parse_temporal_window("past 7 days summary", now_cn).unwrap(),
            rolling
        );
    }

    #[test]
    fn parses_explicit_dates_and_ranges_and_ignores_alphanumeric_codes() {
        let now_utc = anchor("2026-06-10T12:00:00+00:00");

        let range = parse_temporal_window("2026-01-01..2026-03-31 milestones", now_utc).unwrap();
        assert_eq!(range.start, "2026-01-01T00:00:00.000000+00:00");
        assert_eq!(range.end, "2026-04-01T00:00:00.000000+00:00");

        let zh_range = parse_temporal_window("2026年1月到3月的项目进度", now_utc).unwrap();
        assert_eq!(zh_range.start, "2026-01-01T00:00:00.000000+00:00");
        assert_eq!(zh_range.end, "2026-04-01T00:00:00.000000+00:00");

        let en_range = parse_temporal_window("between March 1 and March 15", now_utc).unwrap();
        assert_eq!(en_range.start, "2026-03-01T00:00:00.000000+00:00");
        assert_eq!(en_range.end, "2026-03-16T00:00:00.000000+00:00");

        // Codes and ordinary non-temporal queries must NOT trigger temporal routing!
        assert!(parse_temporal_window("INV-2026-03 status", now_utc).is_none());
        assert!(parse_temporal_window("Project Alpha dependencies", now_utc).is_none());
        assert!(parse_temporal_window("陶艺教室的预约编号", now_utc).is_none());
        assert!(parse_temporal_window("May I ask about Rust?", now_utc).is_none());
        assert!(parse_temporal_window("连续三个月坚持跑步", now_utc).is_none());
    }

    #[test]
    fn open_year_respects_sentence_punctuation_and_anchor() {
        let now = anchor("2026-04-15T00:30:00+08:00");
        let range = parse_temporal_window("updates since 2025", now).unwrap();
        assert_eq!(
            parse_temporal_window("updates since 2025. Next steps?", now),
            Some(range)
        );
        assert!(parse_temporal_window("updates since 2027", now).is_none());
        assert_eq!(
            parse_temporal_window("in 2025.03.02", now),
            parse_temporal_window("2025-03-02", now)
        );
        assert!(parse_temporal_window("since 2025.13", now).is_none());
        assert_eq!(
            parse_temporal_window("since 2025.02.30 yesterday", now),
            parse_temporal_window("yesterday", now)
        );
    }

    #[test]
    fn malformed_ranges_never_fall_back_to_the_other_endpoint() {
        let now = anchor("2026-04-15T00:30:00+08:00");
        let yesterday = parse_temporal_window("yesterday", now).unwrap();
        for range in [
            "between February 30, 2026 and March 1, 2026",
            "from March 2, 2026 to April 31, 2026",
            "between 2026-13-01 and 2026-03-02",
            "2026-13-01..2026-03-02",
            "2026年1月1日到13月2日",
        ] {
            assert_eq!(parse_temporal_window(range, now), None, "{range}");
            assert_eq!(
                parse_temporal_window(&format!("{range} yesterday"), now).as_ref(),
                Some(&yesterday),
                "{range}"
            );
        }
        assert_eq!(
            parse_temporal_window("from home to yesterday", now),
            Some(yesterday)
        );
    }

    #[test]
    fn skips_invalid_calendar_dates_in_ranges_and_resolves_since_year_open_ended() {
        let now_cn = anchor("2026-04-15T00:30:00+08:00");
        let expected_today = parse_temporal_window("今天记录", now_cn).unwrap();
        let expected_yesterday = parse_temporal_window("昨天发生了什么", now_cn).unwrap();

        // Invalid calendar dates inside range patterns must not abort parsing of valid cues.
        assert_eq!(
            parse_temporal_window("2026-02-30..2026-03-01 昨天发生了什么", now_cn).unwrap(),
            expected_yesterday
        );
        assert_eq!(
            parse_temporal_window("3月32日到15日 今天记录", now_cn).unwrap(),
            expected_today
        );
        assert_eq!(
            parse_temporal_window("2026年2月30日到3月1日 昨天发生了什么", now_cn).unwrap(),
            expected_yesterday
        );
        assert_eq!(
            parse_temporal_window("2026年2月30日 昨天发生了什么", now_cn).unwrap(),
            expected_yesterday
        );

        // A valid subsequent range in the same query is still resolved.
        let second_range =
            parse_temporal_window("2026-02-30..2026-03-01 2026-04-01..2026-04-05 进度", now_cn)
                .unwrap();
        assert_eq!(second_range.start, "2026-03-31T16:00:00.000000+00:00");
        assert_eq!(second_range.end, "2026-04-05T16:00:00.000000+00:00");
        assert_eq!(second_range.kind, "explicit_range");

        // Standalone invalid dates/ranges without any valid cue return None.
        assert!(parse_temporal_window("2026-02-30..2026-03-01", now_cn).is_none());
        assert!(parse_temporal_window("3月32日 发生了什么", now_cn).is_none());

        // "since YYYY" covers YYYY-01-01 through local today (today+1 exclusive), not capped at YYYY+1-01-01.
        let since_2025 = parse_temporal_window("what changed since 2025?", now_cn).unwrap();
        assert_eq!(since_2025.start, "2024-12-31T16:00:00.000000+00:00");
        assert_eq!(since_2025.end, "2026-04-15T16:00:00.000000+00:00");
        assert_eq!(since_2025.kind, "explicit_range");

        let since_2026 = parse_temporal_window("milestones since 2026", now_cn).unwrap();
        assert_eq!(since_2026.start, "2025-12-31T16:00:00.000000+00:00");
        assert_eq!(since_2026.end, "2026-04-15T16:00:00.000000+00:00");

        // "in 2025" remains strictly bounded to calendar year 2025.
        let in_2025 = parse_temporal_window("notes in 2025", now_cn).unwrap();
        assert_eq!(in_2025.start, "2024-12-31T16:00:00.000000+00:00");
        assert_eq!(in_2025.end, "2025-12-31T16:00:00.000000+00:00");
        assert_eq!(in_2025.kind, "explicit_year");
    }
}
