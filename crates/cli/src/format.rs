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
