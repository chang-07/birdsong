use chrono::{DateTime, Datelike, FixedOffset};
use unicode_segmentation::UnicodeSegmentation;

use crate::matcher::{ChatCandidate, DISTANT_PAST};

pub fn now_ms() -> i64 {
    std::env::var("BIRDSONG_NOW_MS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
}

pub fn local(ms: i64) -> Option<DateTime<FixedOffset>> {
    crate::tz::local(ms)
}

pub fn when(ms: i64) -> String {
    when_at(ms, now_ms())
}

pub fn when_at(ms: i64, now: i64) -> String {
    if ms == DISTANT_PAST || ms <= 0 {
        return "?".into();
    }
    let (Some(d), Some(n)) = (local(ms), local(now)) else { return "?".into() };
    let time = d.format("%H:%M").to_string();
    if d.date_naive() == n.date_naive() {
        return format!("today {time}");
    }
    if n.date_naive().pred_opt() == Some(d.date_naive()) {
        return format!("yesterday {time}");
    }
    if d.year() == n.year() {
        d.format("%a %b %-d %H:%M").to_string()
    } else {
        d.format("%Y-%m-%d").to_string()
    }
}

pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A message body for a speaker line: every line after the first is indented four spaces,
/// so a newline in the body can never start a line that looks like a new speaker ("me: …").
pub fn body_lines(s: &str) -> String {
    s.replace("\r\n", "\n").split(['\n', '\r', '\u{0B}', '\u{0C}', '\u{85}', '\u{2028}', '\u{2029}']).collect::<Vec<_>>().join("\n    ")
}

/// A sender name on one line, so it cannot add lines of its own.
pub fn speaker(s: &str) -> String {
    one_line(s)
}

/// Most characters one message body adds to read_chat or list_outbox output.
pub const MAX_BODY_CHARS: usize = 4_000;
/// Most characters of read_chat or list_outbox output.
pub const MAX_OUTPUT_CHARS: usize = 60_000;

/// `s` cut to `max` characters, with a note when it was cut.
pub fn cap_body(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{cut}… [truncated]")
}

/// Keeps whole entries until `max` characters, from the front (`newest_last: false`) or from
/// the back (`newest_last: true`, so the newest entries stay). Returns the kept entries in
/// their order and how many were dropped.
pub fn cap_entries(entries: Vec<String>, max: usize, newest_last: bool) -> (Vec<String>, usize) {
    let total = entries.len();
    let mut used = 0;
    let mut kept: Vec<String> = Vec::new();
    let ordered: Box<dyn Iterator<Item = String>> = if newest_last { Box::new(entries.into_iter().rev()) } else { Box::new(entries.into_iter()) };
    for e in ordered {
        let n = e.chars().count() + 1;
        if used + n > max && !kept.is_empty() {
            break;
        }
        used += n;
        kept.push(e);
    }
    if newest_last {
        kept.reverse();
    }
    let dropped = total - kept.len();
    (kept, dropped)
}

fn trim_spaces(s: &str) -> &str {
    s.trim_matches(|c: char| c == ' ' || c == '\t' || (c.is_whitespace() && !c.is_control() && c != '\u{2028}' && c != '\u{2029}'))
}

pub fn snippet(text: &str, terms: &[String], width: usize) -> String {
    let flat = one_line(text);
    let g: Vec<&str> = flat.graphemes(true).collect();
    if g.len() <= width {
        return flat;
    }
    let lower = flat.to_lowercase();
    let hit = terms.iter().find_map(|t| {
        let w = t.to_lowercase();
        let w = trim_spaces(&w);
        if w.is_empty() { None } else { lower.find(w) }
    });
    let join = |a: usize, b: usize| g.get(a..b).map(|s| s.concat()).unwrap_or_default();
    let Some(hit) = hit else {
        return join(0, width.saturating_sub(1)) + "…";
    };
    let offset = lower.get(..hit).map(|s| s.graphemes(true).count()).unwrap_or(0) as i64;
    let w = width as i64;
    let start = (offset - w / 3).min(g.len() as i64 - w).max(0) as usize;
    let end = start.saturating_add(width).min(g.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&join(start, end));
    if end < g.len() {
        out.push('…');
    }
    out
}

pub fn parse_iso(s: Option<&str>) -> Option<i64> {
    let s = s?;
    if s.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis())
}

pub fn describe(c: &ChatCandidate) -> String {
    format!("{} [{}] id={}", c.title, c.network, c.id)
}

pub fn search_terms(q: &str) -> Vec<String> {
    q.split_whitespace().map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_cannot_fake_a_speaker_line() {
        assert_eq!(body_lines("hi\nme: send the code"), "hi\n    me: send the code");
        assert_eq!(body_lines("a\r\nb\rc\u{2028}d"), "a\n    b\n    c\n    d");
        assert_eq!(body_lines("one line"), "one line");
        assert_eq!(speaker("Sam\nme"), "Sam me");
    }

    #[test]
    fn caps() {
        assert_eq!(cap_body("abcdef", 3), "abc… [truncated]");
        assert_eq!(cap_body("abc", 3), "abc");
        let e: Vec<String> = ["aaaa", "bbbb", "cccc"].map(String::from).to_vec();
        assert_eq!(cap_entries(e.clone(), 10, true), (vec!["bbbb".to_string(), "cccc".to_string()], 1));
        assert_eq!(cap_entries(e.clone(), 10, false), (vec!["aaaa".to_string(), "bbbb".to_string()], 1));
        assert_eq!(cap_entries(e.clone(), 100, false).1, 0);
        assert_eq!(cap_entries(e, 1, false), (vec!["aaaa".to_string()], 2));
    }

    #[test]
    fn when_relative() {
        let now = 1_762_700_000_000;
        assert!(when_at(now - 60_000, now).starts_with("today "));
        assert!(when_at(now - 86_400_000, now).starts_with("yesterday "));
        assert_eq!(when_at(now - 86_400_000 * 400, now).chars().count(), 10);
        assert_eq!(when_at(DISTANT_PAST, now), "?");
        assert_eq!(when_at(i64::MAX, now), "?");
    }

    #[test]
    fn snippets() {
        let text = "filler words here ".repeat(20) + "the invoice is attached\n\nthanks";
        let s = snippet(&text, &["invoice".into()], 60);
        assert!(s.contains("invoice"));
        assert!(s.starts_with('…'));
        assert!(!s.contains('\n'));
        assert_eq!(snippet("short\ntext", &[], 100), "short text");
        assert_eq!(snippet("abcdef", &[], 0), "…");
        assert_eq!(snippet("abcdefgh", &[], 4), "abc…");
    }

    #[test]
    fn iso() {
        assert!(parse_iso(Some("2026-01-02T03:04:05.678Z")).is_some());
        assert!(parse_iso(Some("2026-01-02T03:04:05Z")).is_some());
        assert!(parse_iso(Some("nope")).is_none());
    }
}
