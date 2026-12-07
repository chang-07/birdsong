use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use unicode_properties::{EmojiStatus, UnicodeEmoji};

use crate::shortcodes::SHORTCODES;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EmojiMatch {
    pub emoji: String,
    pub name: String,
}

struct Entry {
    emoji: String,
    name: String,
    words: Vec<String>,
}

const RANGES: [(u32, u32); 9] = [
    (0x1F300, 0x1F5FF),
    (0x1F600, 0x1F64F),
    (0x1F680, 0x1F6FF),
    (0x1F900, 0x1F9FF),
    (0x1FA70, 0x1FAFF),
    (0x2600, 0x26FF),
    (0x2700, 0x27BF),
    (0x2300, 0x23FF),
    (0x2B00, 0x2BFF),
];

static CODES: LazyLock<BTreeMap<&'static str, &'static str>> = LazyLock::new(|| SHORTCODES.iter().copied().collect());

pub fn shortcode(name: &str) -> Option<&'static str> {
    CODES.get(name).copied()
}

fn is_emoji_presentation(c: char) -> bool {
    matches!(
        c.emoji_status(),
        EmojiStatus::EmojiPresentation
            | EmojiStatus::EmojiPresentationAndModifierBase
            | EmojiStatus::EmojiPresentationAndEmojiComponent
            | EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent
    )
}

static INDEX: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    let mut out = Vec::new();
    for (code, emoji) in CODES.iter() {
        out.push(Entry {
            emoji: (*emoji).to_string(),
            name: (*code).to_string(),
            words: code.split(['_', '-']).filter(|w| !w.is_empty()).map(str::to_string).collect(),
        });
    }
    let mut seen = HashSet::new();
    for (lo, hi) in RANGES {
        for v in lo..=hi {
            let Some(c) = char::from_u32(v) else { continue };
            if !is_emoji_presentation(c) {
                continue;
            }
            let Some(raw) = unicode_names2::name(c) else { continue };
            let name = raw.to_string().to_lowercase().replace(' ', "_");
            if !seen.insert(name.clone()) {
                continue;
            }
            let words = name.split('_').filter(|w| !w.is_empty()).map(str::to_string).collect();
            out.push(Entry { emoji: c.to_string(), name, words });
        }
    }
    out
});

pub fn matches(query: &str, limit: usize) -> Vec<EmojiMatch> {
    let q = query.to_lowercase();
    let q = q.trim_matches([':', ' ']);
    if q.chars().count() < 2 {
        return Vec::new();
    }
    let q_words: Vec<&str> = q.split(['_', ' ', '-']).filter(|w| !w.is_empty()).collect();
    let mut scored: Vec<(usize, usize, &Entry)> = Vec::new();
    for (order, e) in INDEX.iter().enumerate() {
        let score = if e.name == q {
            Some(0)
        } else if e.name.starts_with(q) {
            Some(1)
        } else if q_words.iter().all(|w| e.words.iter().any(|ew| ew.starts_with(w))) {
            Some(2 + e.words.len())
        } else if e.name.contains(q) {
            Some(20)
        } else {
            None
        };
        if let Some(s) = score {
            scored.push((s, order, e));
        }
    }
    scored.sort_by_key(|(s, o, _)| (*s, *o));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, _, e) in scored {
        if out.len() >= limit {
            break;
        }
        if seen.insert(e.emoji.clone()) {
            out.push(EmojiMatch { emoji: e.emoji.clone(), name: e.name.clone() });
        }
    }
    out
}

fn is_token_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '+')
}

fn opens_token(head: &str) -> bool {
    head.chars().next_back().is_none_or(|c| c.is_whitespace() || "([{\"'".contains(c))
}

pub fn query_at(text: &str, cursor: usize) -> Option<(usize, String)> {
    let before = text.get(..cursor)?;
    let colon = before.rfind(':')?;
    let token = before.get(colon + 1..)?;
    if token.chars().count() < 2 || !token.chars().all(is_token_char) || !opens_token(before.get(..colon)?) {
        return None;
    }
    Some((colon, token.to_string()))
}

pub fn closed_at(text: &str, cursor: usize) -> Option<(usize, String)> {
    let body = text.get(..cursor)?.strip_suffix(':')?;
    let open = body.rfind(':')?;
    let name = body.get(open + 1..)?.to_lowercase();
    if name.is_empty() || !name.chars().all(is_token_char) || !opens_token(body.get(..open)?) {
        return None;
    }
    let emoji = match shortcode(&name) {
        Some(e) => e.to_string(),
        None => matches(&name, 1).into_iter().find(|m| m.name == name)?.emoji,
    };
    Some((open, emoji))
}

pub fn active_token(text: &str) -> Option<String> {
    query_at(text, text.len()).map(|(_, token)| token)
}

pub fn replacing_token(text: &str, emoji: &str) -> String {
    match query_at(text, text.len()).and_then(|(c, _)| text.get(..c)) {
        Some(head) => format!("{head}{emoji} "),
        None => text.to_string(),
    }
}

pub fn expand_closed_shortcode(text: &str) -> Option<String> {
    let (open, emoji) = closed_at(text, text.len())?;
    Some(format!("{}{emoji}", text.get(..open)?))
}

pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i64> {
    let q: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if q.is_empty() {
        return Some(0);
    }
    let c: Vec<char> = candidate.to_lowercase().chars().collect();
    let (mut qi, mut score, mut last, mut streak) = (0usize, 0i64, -2i64, 0i64);
    for (ci, ch) in c.iter().enumerate() {
        if qi >= q.len() || q.get(qi) != Some(ch) {
            continue;
        }
        let ci = ci as i64;
        let boundary = ci == 0 || !c.get((ci - 1) as usize).is_some_and(|p| p.is_alphabetic());
        let adjacent = ci == last + 1;
        streak = if adjacent { streak + 1 } else { 0 };
        score += 1 + if boundary { 8 } else { 0 } + streak * 4 - if adjacent { 0 } else { (ci - last).min(6) };
        last = ci;
        qi += 1;
    }
    if qi != q.len() {
        return None;
    }
    if c.starts_with(&q) {
        score += 20;
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_checks_from_swift() {
        assert_eq!(matches("sob", 8).first().map(|m| m.emoji.as_str()), Some("😭"));
        assert_eq!(expand_closed_shortcode("this is :fire:").as_deref(), Some("this is 🔥"));
        assert_eq!(active_token("at 10:30"), None);
    }

    #[test]
    fn matches_rank_and_dedupe() {
        let m = matches(":thumbs", 8);
        assert_eq!(m.iter().take(2).map(|m| m.emoji.as_str()).collect::<Vec<_>>(), ["👎", "👍"]);
        let emojis: Vec<_> = m.iter().map(|m| &m.emoji).collect();
        let unique: HashSet<_> = emojis.iter().collect();
        assert_eq!(emojis.len(), unique.len());
        assert!(matches("x", 8).is_empty());
        assert!(matches("::", 8).is_empty());
        assert_eq!(matches("face", 3).len(), 3);
        assert!(matches("grinning face", 8).iter().any(|m| m.name == "grinning_face" && m.emoji == "😀"));
        assert!(matches("rocket", 8).iter().any(|m| m.emoji == "🚀"));
    }

    #[test]
    fn tokens() {
        assert_eq!(active_token(":fi").as_deref(), Some("fi"));
        assert_eq!(active_token("hey :thumbs_up").as_deref(), Some("thumbs_up"));
        assert_eq!(active_token("hey:th"), None);
        assert_eq!(active_token("hey :t"), None);
        assert_eq!(active_token("no colon"), None);
        assert_eq!(active_token("hey :ab cd"), None);
        assert_eq!(active_token("é :+1").as_deref(), Some("+1"));
        assert_eq!(replacing_token("hey :thu", "👍"), "hey 👍 ");
        assert_eq!(replacing_token("plain", "👍"), "plain");
    }

    #[test]
    fn closed_shortcodes() {
        assert_eq!(expand_closed_shortcode(":sob:").as_deref(), Some("😭"));
        assert_eq!(expand_closed_shortcode("ok :ROCKET:").as_deref(), Some("ok 🚀"));
        assert_eq!(expand_closed_shortcode("ok :grinning_face:").as_deref(), Some("ok 😀"));
        assert_eq!(expand_closed_shortcode("10:30:"), None);
        assert_eq!(expand_closed_shortcode("::"), None);
        assert_eq!(expand_closed_shortcode(":no such:"), None);
        assert_eq!(expand_closed_shortcode(":zzzzqq:"), None);
        assert_eq!(expand_closed_shortcode("🎉:"), None);
    }

    #[test]
    fn common_shortcodes_close_and_suggest() {
        let cases = [
            ("sob", "😭"),
            ("joy", "😂"),
            ("thumbsup", "👍"),
            ("+1", "👍"),
            ("-1", "👎"),
            ("heart", "❤️"),
            ("fire", "🔥"),
            ("pray", "🙏"),
            ("skull", "💀"),
        ];
        for (name, emoji) in cases {
            let typed = format!("hey :{name}:");
            assert_eq!(closed_at(&typed, typed.len()), Some((4, emoji.to_string())), "{name}");
            assert_eq!(matches(name, 6).first().map(|m| m.emoji.as_str()), Some(emoji), "{name}");
        }
        assert_eq!(matches("so", 6).first().map(|m| m.emoji.as_str()), Some("😭"));
    }

    #[test]
    fn query_tracks_the_cursor() {
        assert_eq!(query_at("hey :sob", 8), Some((4, "sob".into())));
        assert_eq!(query_at(":so", 3), Some((0, "so".into())));
        assert_eq!(query_at("(:so", 4), Some((1, "so".into())));
        assert_eq!(query_at("hey :sob there", 8), Some((4, "sob".into())));
        assert_eq!(query_at("hey :sob there", 14), None);
        assert_eq!(query_at("hey :s", 6), None);
        assert_eq!(query_at("at 10:30", 8), None);
        assert_eq!(query_at("see http://ex", 13), None);
        assert_eq!(query_at("😭 :jo", "😭 :jo".len()), Some(("😭 ".len(), "jo".into())));
        assert_eq!(query_at("hey :sob", 99), None);
    }

    #[test]
    fn closed_tracks_the_cursor() {
        let text = "a :fire: b";
        assert_eq!(closed_at(text, 8), Some((2, "🔥".into())));
        assert_eq!(closed_at(text, text.len()), None);
        assert_eq!(closed_at(":sob:", 4), None);
        assert_eq!(closed_at("x:sob:", 6), None);
        assert_eq!(closed_at("hey: you said:", 14), None);
        assert_eq!(closed_at("http://x:", 9), None);
        assert_eq!(closed_at("😭 :joy:", "😭 :joy:".len()), Some(("😭 ".len(), "😂".into())));
    }

    #[test]
    fn fuzzy() {
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        assert_eq!(fuzzy_score("xyz", "abc"), None);
        assert_eq!(fuzzy_score("ab", "abc"), Some(32));
        assert_eq!(fuzzy_score("ac", "abc"), Some(6));
        let prefix = fuzzy_score("arch", "Archive").unwrap();
        let inner = fuzzy_score("arch", "Search").unwrap();
        assert!(prefix > inner);
        assert_eq!(fuzzy_score("m r", "Mark read"), Some(6));
    }
}
