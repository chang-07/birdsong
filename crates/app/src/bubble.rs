use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::rc::Rc;

use birdsong_core::{Message, text};
use gpui_kit::SharedString;

pub struct Prepared {
    pub quote: Option<SharedString>,
    pub rest: SharedString,
    pub day: Option<i32>,
    pub time: SharedString,
    url: OnceCell<Option<String>>,
}

impl Prepared {
    pub fn new(msg: &Message) -> Self {
        let body = text::plain(&msg.body);
        let (quote, rest) = text::split_reply(&body);
        Self {
            quote: quote.map(|q| SharedString::from(q.to_string())),
            rest: SharedString::from(rest.to_string()),
            day: crate::format::day(msg.sent_at),
            time: SharedString::from(crate::format::time(msg.sent_at)),
            url: OnceCell::new(),
        }
    }

    pub fn link(&self) -> Option<&str> {
        if !crate::embeds::enabled() {
            return None;
        }
        self.url.get_or_init(|| crate::embeds::first_url(&self.rest)).as_deref()
    }
}

fn body_key(body: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    body.hash(&mut h);
    h.finish()
}

#[derive(Default)]
pub struct Cache {
    /// Keyed by message id; the u64 is a hash of the body, so an edit of the same length still shows.
    bubbles: HashMap<String, (u64, Rc<Prepared>)>,
    plain: HashMap<String, (u64, SharedString)>,
    media: BTreeSet<usize>,
}

impl Cache {
    pub fn get(&mut self, msg: &Message) -> Rc<Prepared> {
        let key = body_key(&msg.body);
        if let Some((k, p)) = self.bubbles.get(&msg.id)
            && *k == key
        {
            return p.clone();
        }
        let p = Rc::new(Prepared::new(msg));
        self.bubbles.insert(msg.id.clone(), (key, p.clone()));
        p
    }

    pub fn plain(&mut self, msg: &Message) -> SharedString {
        let key = body_key(&msg.body);
        if let Some((k, text)) = self.plain.get(&msg.id)
            && *k == key
        {
            return text.clone();
        }
        let text = SharedString::from(text::plain(&msg.body));
        self.plain.insert(msg.id.clone(), (key, text.clone()));
        text
    }

    pub fn note_media(&mut self, ix: usize) {
        self.media.insert(ix);
    }

    /// Older messages were put in front of the thread: every index moves down.
    pub fn shift(&mut self, by: usize) {
        self.media = self.media.iter().map(|ix| ix + by).collect();
    }

    pub fn forget_from(&mut self, ix: usize) {
        self.media.split_off(&ix);
    }

    pub fn media_runs(&self) -> Vec<Range<usize>> {
        let mut runs: Vec<Range<usize>> = Vec::new();
        for &ix in &self.media {
            match runs.last_mut() {
                Some(r) if r.end == ix => r.end = ix + 1,
                _ => runs.push(ix..ix + 1),
            }
        }
        runs
    }

    pub fn clear(&mut self) {
        self.bubbles.clear();
        self.plain.clear();
        self.media.clear();
    }
}

pub fn snippet(body: &str, max: usize) -> String {
    let cut = body.char_indices().nth(max).map_or(body.len(), |(i, _)| i);
    let mut head = body.get(..cut).unwrap_or(body);
    if cut < body.len() {
        if let Some(lt) = head.rfind('<')
            && head.rfind('>').is_none_or(|gt| gt < lt)
        {
            head = head.get(..lt).unwrap_or(head);
        }
        if let Some(amp) = head.rfind('&')
            && head.get(amp..).is_some_and(|tail| !tail.contains(';'))
        {
            head = head.get(..amp).unwrap_or(head);
        }
    }
    text::plain(head).replace('\n', " ")
}

#[cfg(test)]
pub(crate) fn sample_thread(n: usize) -> Vec<Message> {
    let senders = ["Sam Lee", "Pat Smith", "Lena Ortiz", "Jo Park", "Ari Cohen", "Mia Rossi", "Theo Brandt", "Noor Haddad"];
    (0..n)
        .map(|i| {
            let who = senders.get(i % senders.len()).copied().unwrap_or("Sam Lee");
            let body = match i % 6 {
                0 => format!("See <b>this</b> &amp; that: https://example.com/post/{i}?ref=chat — thoughts?"),
                1 => format!("{}Sam: earlier message {i}\nok sounds good, talk at {i}", text::REPLY_MARKER),
                2 => "lol :joy: that's great".to_string(),
                3 => format!("Meeting moved to {}pm, bring the notes from last week and the draft for review", i % 12),
                4 => format!("<p>Para one {i}</p><p>Para two with <a href=\"https://x.org\">link</a></p>"),
                _ => format!("short {i}"),
            };
            Message {
                id: format!("m{i}"),
                conversation_id: "c1".into(),
                account_id: "a1".into(),
                external_id: format!("e{i}"),
                sender_name: who.into(),
                sender_handle: who.to_lowercase().replace(' ', "."),
                sent_at: 1_760_000_000_000 + i as i64 * 97_000,
                subject: None,
                body,
                outbound: i % 5 == 0,
                read: true,
                attachments: vec![],
                html: None,
                reactions: vec![],
                receipt: Default::default(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_cuts_on_char_boundaries_and_drops_partial_markup() {
        assert_eq!(snippet("héllo wörld", 4), "héll");
        assert_eq!(snippet("a <b>bold</b> line", 100), "a bold line");
        assert_eq!(snippet("keep <b>this</b> but <a href=\"https://exam", 30), "keep this but");
        assert_eq!(snippet("fish &amp; chips &am", 19), "fish & chips");
        assert_eq!(snippet("one\ntwo", 50), "one two");
    }

    #[test]
    fn cache_reuses_until_the_body_changes() {
        let mut msgs = sample_thread(3);
        let mut cache = Cache::default();
        let Some(first) = msgs.first_mut() else { return };
        let a = cache.get(first);
        assert!(Rc::ptr_eq(&a, &cache.get(first)));
        assert_eq!(a.rest.as_ref(), "See this & that: https://example.com/post/0?ref=chat — thoughts?");
        first.body.push_str(" edited");
        assert!(!Rc::ptr_eq(&a, &cache.get(first)));
        // An edit that keeps the length must still show the new text.
        first.body = "short A".into();
        assert_eq!(cache.get(first).rest.as_ref(), "short A");
        assert_eq!(cache.plain(first).as_ref(), "short A");
        first.body = "short B".into();
        assert_eq!(cache.get(first).rest.as_ref(), "short B");
        assert_eq!(cache.plain(first).as_ref(), "short B");
        let Some(reply) = msgs.get(1) else { return };
        let p = cache.get(reply);
        assert_eq!(p.quote.as_ref().map(|q| q.as_ref()), Some("Sam: earlier message 1"));
        assert_eq!(p.rest.as_ref(), "ok sounds good, talk at 1");
    }

    #[test]
    fn media_items_coalesce_into_runs() {
        let mut cache = Cache::default();
        for ix in [3, 4, 5, 9, 12, 13] {
            cache.note_media(ix);
        }
        assert_eq!(cache.media_runs(), vec![3..6, 9..10, 12..14]);
        cache.forget_from(10);
        assert_eq!(cache.media_runs(), vec![3..6, 9..10]);
    }

    #[test]
    fn links_are_only_scanned_when_previews_are_on() {
        let msgs = sample_thread(1);
        let Some(msg) = msgs.first() else { return };
        let p = Prepared::new(msg);
        let was = crate::embeds::enabled();
        crate::embeds::set_enabled(false);
        assert_eq!(p.link(), None);
        assert!(p.url.get().is_none());
        crate::embeds::set_enabled(true);
        assert_eq!(p.link(), Some("https://example.com/post/0?ref=chat"));
        crate::embeds::set_enabled(was);
    }

    fn per_frame_before(msgs: &[Message]) -> usize {
        let mut n = 0;
        for (ix, msg) in msgs.iter().enumerate() {
            let prev = ix.checked_sub(1).and_then(|p| msgs.get(p));
            let new_day = prev.is_none_or(|p| crate::format::day(p.sent_at).zip(crate::format::day(msg.sent_at)).is_none_or(|(a, b)| a != b));
            let body = text::plain(&msg.body);
            let (quote, rest) = text::split_reply(&body);
            let (quote, rest) = (quote.map(str::to_string), rest.to_string());
            let url = crate::embeds::first_url(&rest);
            let time = crate::format::time(msg.sent_at);
            n += rest.len() + quote.map_or(0, |q| q.len()) + url.map_or(0, |u| u.len()) + time.len() + usize::from(new_day);
        }
        n
    }

    fn per_frame_after(cache: &mut Cache, msgs: &[Message]) -> usize {
        let mut n = 0;
        let mut prev_day = None;
        for msg in msgs {
            let p = cache.get(msg);
            let new_day = prev_day.is_none() || prev_day != Some(p.day);
            prev_day = Some(p.day);
            n += p.rest.len() + p.quote.as_ref().map_or(0, |q| q.len()) + p.link().map_or(0, str::len) + p.time.len() + usize::from(new_day);
        }
        n
    }

    #[test]
    #[ignore]
    fn bench_bubble_prep() {
        let msgs = sample_thread(10_000);
        let was = crate::embeds::enabled();
        for on in [false, true] {
            crate::embeds::set_enabled(on);
            let t = std::time::Instant::now();
            let a = per_frame_before(&msgs);
            let before = t.elapsed();
            let mut cache = Cache::default();
            let t = std::time::Instant::now();
            let b = per_frame_after(&mut cache, &msgs);
            let cold = t.elapsed();
            let t = std::time::Instant::now();
            let c = per_frame_after(&mut cache, &msgs);
            let warm = t.elapsed();
            eprintln!(
                "bubble prep, 10k messages, previews {}: uncached {:.2} ms, cold cache {:.2} ms, warm cache {:.2} ms ({a} {b} {c})",
                if on { "on" } else { "off" },
                before.as_secs_f64() * 1e3,
                cold.as_secs_f64() * 1e3,
                warm.as_secs_f64() * 1e3,
            );
        }
        crate::embeds::set_enabled(was);
    }

    #[test]
    #[ignore]
    fn bench_search_snippet() {
        let long: String = (0..400).map(|i| format!("<p>Line {i} of a long email with <b>markup</b> &amp; entities.</p>\n")).collect();
        let n = 200;
        let t = std::time::Instant::now();
        let mut a = 0;
        for _ in 0..n {
            a += text::plain(&long).replace('\n', " ").len();
        }
        let full = t.elapsed();
        let t = std::time::Instant::now();
        let mut b = 0;
        for _ in 0..n {
            b += snippet(&long, 300).len();
        }
        let cut = t.elapsed();
        eprintln!(
            "search row, {} KB email body: full plain() {:.1} µs/row, snippet {:.1} µs/row ({a} {b})",
            long.len() / 1024,
            full.as_secs_f64() * 1e6 / n as f64,
            cut.as_secs_f64() * 1e6 / n as f64,
        );
    }
}
