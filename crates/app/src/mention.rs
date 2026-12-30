use std::collections::HashSet;
use std::rc::Rc;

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

/// The distinct people who wrote in a thread, most recent first, stopping at `limit`.
pub fn people<'a>(senders: impl DoubleEndedIterator<Item = (&'a str, &'a str, bool)>, limit: usize) -> Vec<Person> {
    let mut out: Vec<Person> = Vec::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut handles: HashSet<&str> = HashSet::new();
    for (name, handle, _) in senders.rev().filter(|(_, _, outbound)| !outbound) {
        let name = crate::format::sender_name(name);
        if name.is_empty() || name == "Unknown" || (!handle.is_empty() && handles.contains(handle)) || !names.insert(name.to_ascii_lowercase()) {
            continue;
        }
        if !handle.is_empty() {
            handles.insert(handle);
        }
        out.push(Person { name, handle: handle.to_string() });
        if out.len() >= limit {
            break;
        }
    }
    out
}

#[derive(Default)]
pub struct Roster(Option<(String, usize, Rc<Vec<Person>>)>);

impl Roster {
    pub fn get(&mut self, conv: &str, len: usize, build: impl FnOnce() -> Vec<Person>) -> Rc<Vec<Person>> {
        if let Some((id, n, people)) = &self.0
            && id == conv
            && *n == len
        {
            return people.clone();
        }
        let people = Rc::new(build());
        self.0 = Some((conv.to_string(), len, people.clone()));
        people
    }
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
        let names: Vec<String> = people(msgs.into_iter(), usize::MAX).into_iter().map(|p| p.name).collect();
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

    #[test]
    fn roster_rebuilds_only_when_the_thread_changes() {
        let mut roster = Roster::default();
        let mut builds = 0;
        let mut get = |conv: &str, len: usize| {
            roster.get(conv, len, || {
                builds += 1;
                vec![Person { name: "Sam".into(), handle: "s".into() }]
            })
        };
        let a = get("c1", 10);
        assert!(Rc::ptr_eq(&a, &get("c1", 10)));
        get("c1", 11);
        get("c2", 11);
        drop(get);
        assert_eq!(builds, 3);
    }

    #[test]
    #[ignore]
    fn bench_mention_people() {
        let msgs = crate::bubble::sample_thread(20_000);
        let n = 20;
        let t = std::time::Instant::now();
        let mut found = 0;
        for _ in 0..n {
            found += people(msgs.iter().map(|m| (m.sender_name.as_str(), m.sender_handle.as_str(), m.outbound)), usize::MAX).len();
        }
        let build = t.elapsed().as_secs_f64() * 1e3 / n as f64;
        let mut roster = Roster::default();
        let t = std::time::Instant::now();
        for _ in 0..n {
            found += roster.get("c1", msgs.len(), || people(msgs.iter().map(|m| (m.sender_name.as_str(), m.sender_handle.as_str(), m.outbound)), usize::MAX)).len();
        }
        let cached = t.elapsed().as_secs_f64() * 1e3 / n as f64;
        eprintln!("mention people over 20k messages: build {build:.3} ms, per keystroke with roster {cached:.4} ms ({found})");
    }
}
