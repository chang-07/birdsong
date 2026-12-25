use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

pub const DISTANT_PAST: i64 = i64::MIN;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChatCandidate {
    pub id: String,
    pub title: String,
    pub network: String,
    pub last_activity: i64,
    pub unread: i64,
    pub aliases: Vec<String>,
}

impl ChatCandidate {
    pub fn new(id: impl Into<String>, title: impl Into<String>, network: impl Into<String>, last_activity: i64) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            network: network.into(),
            last_activity,
            unread: 0,
            aliases: vec![],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatMatch {
    Found(ChatCandidate, Vec<ChatCandidate>),
    Ambiguous(Vec<ChatCandidate>),
    None(Vec<ChatCandidate>),
}

fn fold_width(c: char) -> char {
    match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        '\u{3000}' => ' ',
        _ => c,
    }
}

pub fn normalize(s: &str) -> String {
    let folded: String = s
        .chars()
        .map(fold_width)
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect();
    let mapped: String = folded.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    mapped.split(' ').filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

fn tokens(s: &str) -> Vec<&str> {
    s.split(' ').filter(|p| !p.is_empty()).collect()
}

fn char_prefix(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub fn score(query: &str, title: &str) -> i32 {
    let q = normalize(query);
    let t = normalize(title);
    if q.is_empty() || t.is_empty() {
        return 0;
    }
    if t == q {
        return 100;
    }
    if !query.chars().any(char::is_alphabetic) {
        let qd: String = query.chars().filter(|c| c.is_numeric()).collect();
        let td: String = title.chars().filter(|c| c.is_numeric()).collect();
        if qd.chars().count() >= 7 && td.chars().count() >= 7 && (td.ends_with(&qd) || qd.ends_with(&td)) {
            return 90;
        }
    }
    if t.starts_with(&format!("{q} ")) {
        return 85;
    }
    if t.starts_with(&q) {
        return 80;
    }
    let qt = tokens(&q);
    let tt = tokens(&t);
    if qt.iter().all(|w| tt.contains(w)) {
        return 75;
    }
    if t.contains(&q) {
        return 65;
    }
    if qt.iter().all(|w| tt.iter().any(|tok| tok.starts_with(w))) {
        return 55;
    }
    let fuzzy = qt.iter().all(|w| {
        let wl = w.chars().count();
        tt.iter().any(|tok| {
            if tok.starts_with(w) {
                return true;
            }
            if wl < 3 {
                return false;
            }
            let allowed = if wl >= 6 { 2 } else { 1 };
            distance(w, tok) <= allowed || distance(w, &char_prefix(tok, wl)) <= allowed
        })
    });
    if fuzzy { 40 } else { 0 }
}

fn best_score(query: &str, c: &ChatCandidate) -> i32 {
    std::iter::once(&c.title).chain(c.aliases.iter()).map(|t| score(query, t)).max().unwrap_or(0)
}

pub fn rank(query: &str, candidates: &[ChatCandidate]) -> Vec<(ChatCandidate, i32)> {
    let mut v: Vec<(ChatCandidate, i32)> =
        candidates.iter().map(|c| (c.clone(), best_score(query, c))).filter(|(_, s)| *s > 0).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.last_activity.cmp(&a.0.last_activity)));
    v
}

/// The lowest score a strict match accepts.
pub const STRICT_MIN: i32 = 75;

pub fn resolve(query: &str, candidates: &[ChatCandidate], strict: bool) -> ChatMatch {
    let q = query.trim();
    let lower = q.to_lowercase();
    if let Some(exact) = candidates
        .iter()
        .find(|c| c.id == q)
        .or_else(|| candidates.iter().find(|c| c.id.to_lowercase() == lower))
    {
        return ChatMatch::Found(exact.clone(), vec![]);
    }
    let ranked = rank(q, candidates);
    if strict {
        let exacts: Vec<ChatCandidate> = ranked.iter().filter(|r| r.1 == 100).map(|r| r.0.clone()).collect();
        if let [one] = exacts.as_slice() {
            return ChatMatch::Found(one.clone(), vec![]);
        }
        if exacts.len() > 1 {
            return ChatMatch::Ambiguous(exacts.into_iter().take(6).collect());
        }
        // Strict matching picks where a draft goes: every query word must be a whole word of
        // the title (75), or the title must start with the query (80, 85), or the number match (90).
        // Word prefixes (55) and substrings (65) are too loose for that.
        let strong: Vec<ChatCandidate> = ranked.iter().filter(|r| r.1 >= STRICT_MIN).map(|r| r.0.clone()).collect();
        if let [one] = strong.as_slice() {
            return ChatMatch::Found(one.clone(), vec![]);
        }
        if strong.len() > 1 {
            return ChatMatch::Ambiguous(strong.into_iter().take(6).collect());
        }
        return ChatMatch::None(closest(q, candidates, 5));
    }
    let Some((top, top_score)) = ranked.first().filter(|r| r.1 >= 40).cloned() else {
        return ChatMatch::None(closest(q, candidates, 5));
    };
    let floor = 40.max(top_score - 10);
    let others = ranked.iter().skip(1).filter(|r| r.1 >= floor).take(4).map(|r| r.0.clone()).collect();
    ChatMatch::Found(top, others)
}

pub fn closest(query: &str, candidates: &[ChatCandidate], limit: usize) -> Vec<ChatCandidate> {
    let q = normalize(query);
    if q.is_empty() {
        let mut v = candidates.to_vec();
        v.sort_by_key(|c| std::cmp::Reverse(c.last_activity));
        v.truncate(limit);
        return v;
    }
    let ql = q.chars().count();
    let similarity = |c: &ChatCandidate| -> f64 {
        std::iter::once(&c.title)
            .chain(c.aliases.iter())
            .map(|title| {
                let t = normalize(title);
                let mut parts = vec![t.clone()];
                parts.extend(tokens(&t).into_iter().map(str::to_string));
                parts
                    .iter()
                    .map(|p| {
                        let len = p.chars().count().max(ql);
                        if len == 0 { 0.0 } else { 1.0 - distance(&q, p) as f64 / len as f64 }
                    })
                    .fold(f64::NEG_INFINITY, f64::max)
            })
            .fold(f64::NEG_INFINITY, f64::max)
    };
    let mut v: Vec<(ChatCandidate, f64)> = candidates.iter().map(|c| (c.clone(), similarity(c))).collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.last_activity.cmp(&a.0.last_activity)));
    v.into_iter().take(limit).map(|x| x.0).collect()
}

pub fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        if let Some(first) = cur.first_mut() {
            *first = i + 1;
        }
        for (j, cb) in b.iter().enumerate() {
            let del = prev.get(j + 1).copied().unwrap_or(usize::MAX - 1) + 1;
            let ins = cur.get(j).copied().unwrap_or(usize::MAX - 1) + 1;
            let sub = prev.get(j).copied().unwrap_or(usize::MAX - 1) + usize::from(ca != cb);
            if let Some(slot) = cur.get_mut(j + 1) {
                *slot = del.min(ins).min(sub);
            }
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev.last().copied().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000_000;

    fn c(id: &str, title: &str, net: &str, ago_s: i64) -> ChatCandidate {
        ChatCandidate::new(id, title, net, NOW - ago_s * 1000)
    }

    fn chats() -> Vec<ChatCandidate> {
        let mut renee = c("c3", "Renée Okafor", "iMessage", 200);
        renee.aliases = vec!["+15550100".into()];
        vec![
            c("c1", "Jordan Pike", "WhatsApp", 0),
            c("c2", "Jordan & Sam trip", "Instagram", 100),
            renee,
            c("c4", "Book Club", "Messenger", 300),
            c("c5", "Mom", "iMessage", 400),
            c("c6", "Mom & Dad", "WhatsApp", 50),
        ]
    }

    fn ids(v: &[ChatCandidate]) -> Vec<&str> {
        v.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn scoring() {
        assert_eq!(score("book club", "Book Club"), 100);
        assert_eq!(score("jordan", "Jordan Pike"), 85);
        assert_eq!(score("pike", "Jordan Pike"), 75);
        assert_eq!(score("renee", "Renée Okafor"), 85);
        assert_eq!(score("jor pi", "Jordan Pike"), 55);
        assert_eq!(score("jordna", "Jordan Pike"), 40);
        assert_eq!(score("zebra", "Jordan Pike"), 0);
        assert_eq!(score("ＢＯＯＫ", "book"), 100);
    }

    #[test]
    fn id_wins() {
        let all = chats();
        assert_eq!(resolve("c4", &all, true), ChatMatch::Found(all.get(3).cloned().unwrap_or_else(|| c("", "", "", 0)), vec![]));
        assert_eq!(resolve("C4", &all, true), ChatMatch::Found(all.get(3).cloned().unwrap_or_else(|| c("", "", "", 0)), vec![]));
    }

    #[test]
    fn loose() {
        let ChatMatch::Found(c, others) = resolve("jordan", &chats(), false) else { unreachable!() };
        assert_eq!(c.id, "c1");
        assert_eq!(ids(&others), vec!["c2"]);
    }

    #[test]
    fn strict() {
        let ChatMatch::Ambiguous(list) = resolve("jordan", &chats(), true) else { unreachable!() };
        let mut got = ids(&list);
        got.sort();
        assert_eq!(got, vec!["c1", "c2"]);
        let ChatMatch::Found(mom, _) = resolve("mom", &chats(), true) else { unreachable!() };
        assert_eq!(mom.id, "c5");
        let ChatMatch::Found(pike, _) = resolve("pike", &chats(), true) else { unreachable!() };
        assert_eq!(pike.id, "c1");
        // Word prefixes and substrings pick nothing when a draft depends on the match.
        assert!(matches!(resolve("jor pi", &chats(), true), ChatMatch::None(_)));
        assert!(matches!(resolve("kafor", &chats(), true), ChatMatch::None(_)));
        let ChatMatch::Found(loose, _) = resolve("jor pi", &chats(), false) else { unreachable!() };
        assert_eq!(loose.id, "c1");
    }

    #[test]
    fn aliases() {
        let ChatMatch::Found(c, _) = resolve("+1 555 0100", &chats(), true) else { unreachable!() };
        assert_eq!(c.id, "c3");
    }

    #[test]
    fn closest_suggestions() {
        let ChatMatch::Found(typo, _) = resolve("bok clb", &chats(), false) else { unreachable!() };
        assert_eq!(typo.id, "c4");
        let ChatMatch::None(near) = resolve("bookclub", &chats(), false) else { unreachable!() };
        assert_eq!(near.first().map(|c| c.id.as_str()), Some("c4"));
        assert_eq!(resolve("", &[], false), ChatMatch::None(vec![]));
    }

    #[test]
    fn levenshtein() {
        assert_eq!(distance("kitten", "sitting"), 3);
        assert_eq!(distance("", "abc"), 3);
        assert_eq!(distance("abc", "abc"), 0);
    }
}
