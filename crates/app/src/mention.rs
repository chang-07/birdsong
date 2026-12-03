const MAX_QUERY: usize = 30;
const MAX_SHOWN: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    pub start: usize,
    pub query: String,
    pub ix: usize,
}

pub fn query_at(text: &str, cursor: usize) -> Option<(usize, String)> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    let query = before.get(at + 1..)?;
    if query.chars().count() > MAX_QUERY || query.contains(char::is_whitespace) {
        return None;
    }
    let opens = before.get(..at)?.chars().next_back().is_none_or(|c| c.is_whitespace() || "([{\"'".contains(c));
    opens.then(|| (at, query.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub handle: String,
}

pub fn people<'a>(senders: impl DoubleEndedIterator<Item = (&'a str, &'a str, bool)>) -> Vec<Person> {
    let mut out: Vec<Person> = Vec::new();
    for (name, handle, _) in senders.rev().filter(|(_, _, outbound)| !outbound) {
        let name = name.trim();
        if name.is_empty() || name == "Unknown" || out.iter().any(|p| p.name.eq_ignore_ascii_case(name) || (!handle.is_empty() && p.handle == handle)) {
            continue;
        }
        out.push(Person { name: name.to_string(), handle: handle.to_string() });
    }
    out
}

pub fn matching(people: &[Person], query: &str) -> Vec<Person> {
    let q = query.to_lowercase();
    people
        .iter()
        .filter(|p| {
            let name = p.name.to_lowercase();
            q.is_empty() || name.split_whitespace().any(|w| w.starts_with(&q)) || name.starts_with(&q)
        })
        .take(MAX_SHOWN)
        .cloned()
        .collect()
}

pub fn inserted(name: &str) -> String {
    format!("@{name} ")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_query_starts_at_a_fresh_at_sign() {
        assert_eq!(query_at("hey @sa", 7), Some((4, "sa".into())));
        assert_eq!(query_at("@", 1), Some((0, String::new())));
        assert_eq!(query_at("(@jo", 4), Some((1, "jo".into())));
        assert_eq!(query_at("mail me@home", 12), None);
        assert_eq!(query_at("@sam lee", 8), None);
        assert_eq!(query_at("hey @sa", 3), None);
    }

    #[test]
    fn people_are_recent_senders_without_me() {
        let msgs = [("Sam Lee", "s", false), ("me", "me", true), ("Pat", "p", false), ("sam lee", "s", false), ("Pat P.", "p", false), ("Unknown", "u", false)];
        let names: Vec<String> = people(msgs.into_iter()).into_iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["Pat P.".to_string(), "sam lee".to_string()]);
    }

    #[test]
    fn matching_checks_each_word() {
        let people: Vec<Person> =
            ["Sam Lee", "Pat Smith", "Lena"].iter().map(|n| Person { name: (*n).into(), handle: n.to_lowercase() }).collect();
        let names: Vec<String> = matching(&people, "le").into_iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["Sam Lee".to_string(), "Lena".to_string()]);
        assert_eq!(matching(&people, "").len(), 3);
        assert!(matching(&people, "zz").is_empty());
        assert_eq!(inserted("Pat"), "@Pat ");
    }
}
