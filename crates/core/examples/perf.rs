#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use std::time::{Duration, Instant};

use birdsong_core::*;

const WORDS: &[&str] = &[
    "meeting", "invoice", "lunch", "tomorrow", "project", "update", "the", "and", "quarterly", "review", "flight",
    "dinner", "call", "deadline", "contract", "photo", "weekend", "birthday", "budget", "draft", "notes", "deploy",
    "please", "thanks", "sounds", "good", "later", "today", "office", "train", "ticket", "coffee", "report", "plan",
];

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn text(&mut self, words: usize) -> String {
        (0..words).map(|_| WORDS[self.below(WORDS.len() as u64) as usize]).collect::<Vec<_>>().join(" ")
    }
}

fn env(key: &str, default: usize) -> usize {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn time<T>(label: &str, runs: usize, mut f: impl FnMut() -> T) {
    let mut samples: Vec<Duration> = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t = Instant::now();
        std::hint::black_box(f());
        samples.push(t.elapsed());
    }
    samples.sort();
    let med = samples[samples.len() / 2];
    let p90 = samples[(samples.len() * 9 / 10).min(samples.len() - 1)];
    println!(
        "{label:<38} min {:>9.3} ms   median {:>9.3} ms   p90 {:>9.3} ms",
        samples[0].as_secs_f64() * 1e3,
        med.as_secs_f64() * 1e3,
        p90.as_secs_f64() * 1e3
    );
}

fn seed(store: &Store, convs: usize, msgs: usize, rng: &mut Rng) -> Duration {
    let accounts = [
        ("demo-mail", AccountKind::Email, "Mail"),
        ("demo-chat", AccountKind::Matrix, "iMessage"),
        ("demo-beeper", AccountKind::Matrix, "Beeper"),
    ];
    for (id, kind, label) in accounts {
        store
            .upsert_account(&Account {
                id: id.into(),
                kind,
                label: label.into(),
                self_handle: format!("me@{id}"),
                color_hex: "#336699".into(),
            })
            .unwrap();
    }
    let base: i64 = 1_700_000_000_000;
    let weights: Vec<f64> = (1..=convs).map(|i| 1.0 / (i as f64).powf(0.9)).collect();
    let total: f64 = weights.iter().sum();
    let mut per_conv: Vec<usize> = weights.iter().map(|w| ((w / total) * msgs as f64).ceil() as usize).collect();
    let mut sum: usize = per_conv.iter().sum();
    let big = env("PERF_BIG", 7_000);
    if convs > 1 {
        per_conv[1] = big;
        sum += big;
    }
    let mut i = 0;
    while sum > msgs + big {
        if i % convs != 1 && per_conv[i % convs] > 1 {
            per_conv[i % convs] -= 1;
            sum -= 1;
        }
        i += 1;
    }
    let html_scale = env("PERF_HTML_SCALE", 1);
    let t = Instant::now();
    let mut n = 0usize;
    for (c, count) in per_conv.iter().enumerate() {
        let (acct, kind, _) = if c == 1 { accounts[1] } else { accounts[c % 3] };
        let members: Vec<String> = (0..1 + rng.below(4)).map(|k| format!("person{}-{k}@x", c)).collect();
        let mut batch = Vec::with_capacity(*count);
        let start = base + rng.below(300 * 86_400_000) as i64;
        for j in 0..*count {
            let outbound = rng.below(10) < 4;
            let sender = &members[rng.below(members.len() as u64) as usize];
            let words = if kind == AccountKind::Email { 40 + rng.below(200) } else { 3 + rng.below(25) } as usize;
            let html_words = (300 + rng.below(700) as usize) * html_scale;
            let html = (kind == AccountKind::Email).then(|| format!("<html><body>{}</body></html>", rng.text(html_words)));
            batch.push(IncomingMessage {
                external_id: format!("m{n}"),
                thread_key: format!("t{c}"),
                thread_title: format!("Thread {c} {}", rng.text(2)),
                participants: members.clone(),
                sender_name: sender.split('@').next().unwrap_or_default().into(),
                sender_handle: if outbound { format!("me@{acct}") } else { sender.clone() },
                sent_at: start + (j as i64) * 600_000,
                subject: (kind == AccountKind::Email).then(|| rng.text(5)),
                body: rng.text(words),
                outbound,
                read: rng.below(100) < 97,
                attachments: vec![],
                html,
            });
            n += 1;
        }
        for chunk in batch.chunks(500) {
            store.ingest_batch(acct, kind, chunk).unwrap();
        }
    }
    t.elapsed()
}

/// Database file plus its WAL, in MB.
fn db_mb(path: &std::path::Path) -> f64 {
    let size = |p: std::path::PathBuf| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    (size(path.to_path_buf()) + size(wal.into())) as f64 / 1e6
}

fn main() {
    let convs = env("PERF_CONVS", 2_000);
    let msgs = env("PERF_MSGS", 50_000);
    let runs = env("PERF_RUNS", 30);
    let dir = tempfile::tempdir().unwrap();
    let path = std::env::var("PERF_DB").map(std::path::PathBuf::from).unwrap_or_else(|_| dir.path().join("perf.sqlite"));
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    if !path.exists() {
        let store = Store::open(&path).unwrap();
        let took = seed(&store, convs, msgs, &mut rng);
        println!("seed {convs} conversations / {msgs} messages: {:.0} ms", took.as_secs_f64() * 1e3);
    }
    println!("db size before open: {:.1} MB", db_mb(&path));
    let t = Instant::now();
    drop(Store::open(&path).unwrap());
    println!("first open (runs migrations): {:.0} ms, db size after: {:.1} MB", t.elapsed().as_secs_f64() * 1e3, db_mb(&path));

    time("open (existing db)", 10.min(runs), || Store::open(&path).unwrap());
    let store = Store::open(&path).unwrap();
    let feed = store.feed(&FeedQuery { limit: 600, ..Default::default() }).unwrap();
    let busiest = feed.iter().max_by_key(|f| f.conversation.unread_count).map(|f| f.conversation.id.clone());

    time("feed all limit 600", runs, || store.feed(&FeedQuery { limit: 600, ..Default::default() }).unwrap());
    time("feed unread limit 600", runs, || {
        store.feed(&FeedQuery { filter: FeedFilter::Unread, limit: 600, ..Default::default() }).unwrap()
    });
    time("feed one account limit 600", runs, || {
        store.feed(&FeedQuery { account_id: Some("demo-chat".into()), limit: 600, ..Default::default() }).unwrap()
    });
    time("counts", runs, || store.counts().unwrap());
    time("unread_conversations", runs, || store.unread_conversations(None, None).unwrap());
    time("conversation_by_external (miss)", runs, || store.conversation_by_external("x", "y").unwrap());
    let largest = {
        let id = Store::identifier(&["demo-chat", "t1"]);
        (store.conversation(&id).unwrap().map(|c| c.1.len()).unwrap_or(0), id)
    };
    time(&format!("conversation open ({} msgs)", largest.0), runs, || store.conversation(&largest.1).unwrap());
    let mail_thread = Store::identifier(&["demo-mail", "t0"]);
    let mail_len = store.conversation(&mail_thread).unwrap().map(|c| c.1.len()).unwrap_or(0);
    time(&format!("email thread open ({mail_len} msgs)"), runs, || store.conversation(&mail_thread).unwrap());
    let typical = feed
        .iter()
        .filter(|f| f.conversation.kind == AccountKind::Email)
        .map(|f| f.conversation.id.clone())
        .find(|id| store.conversation_tail(id, 40).unwrap().is_some_and(|c| (10..40).contains(&c.1.len())));
    if let Some(id) = typical {
        let n = store.conversation(&id).unwrap().map(|c| c.1.len()).unwrap_or(0);
        time(&format!("email thread open ({n} msgs)"), runs, || store.conversation(&id).unwrap());
    }
    time("feed 600 on a fresh store", 10.min(runs), || {
        let s = Store::open(&path).unwrap();
        s.feed(&FeedQuery { limit: 600, ..Default::default() }).unwrap()
    });
    time("unread scan on a fresh store", 10.min(runs), || {
        let s = Store::open(&path).unwrap();
        (s.counts().unwrap(), s.unread_conversations(None, None).unwrap())
    });
    if let Some(id) = &feed.first().map(|f| f.conversation.id.clone()) {
        time("conversation_meta", runs, || store.conversation_meta(id).unwrap());
    }
    for q in ["meeting", "quarterly review", "the"] {
        time(&format!("search {q:?} limit 60"), runs, || store.search(q, 60).unwrap());
    }
    if let Some(id) = busiest {
        time("mark_read toggle", runs, || {
            store.mark_read(&id, true).unwrap();
            store.mark_read(&id, false).unwrap();
        });
    }

    let mut k = 0usize;
    time("last msg of 7000-msg chat (full load)", runs, || store.conversation(&largest.1).unwrap().and_then(|c| c.1.last().cloned()));
    time("last msg of 7000-msg chat (tail 1)", runs, || store.conversation_tail(&largest.1, 1).unwrap().and_then(|c| c.1.last().cloned()));
    time("search \"a\" (1 char) limit 80", runs, || store.search("a", 80).unwrap());
    {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = std::sync::Arc::new(Store::open(&path).unwrap());
        let bg: Vec<_> = (0..2)
            .map(|_| {
                let (stop, store, id) = (stop.clone(), shared.clone(), largest.1.clone());
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let _ = store.conversation(&id);
                        let _ = store.search("meeting", 80);
                    }
                })
            })
            .collect();
        time("feed 600 while 2 threads read", runs, || shared.feed(&FeedQuery { limit: 600, ..Default::default() }).unwrap());
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for t in bg {
            t.join().unwrap();
        }
    }

    time("ingest 1 new inbound message", runs, || {
        k += 1;
        store
            .ingest(
                "demo-beeper",
                AccountKind::Matrix,
                &IncomingMessage {
                    external_id: format!("live{k}"),
                    thread_key: "t2".into(),
                    thread_title: "Thread 2".into(),
                    participants: vec!["person2-0@x".into()],
                    sender_name: "person2".into(),
                    sender_handle: "person2-0@x".into(),
                    sent_at: 1_800_000_000_000 + k as i64,
                    subject: None,
                    body: "new message arriving now".into(),
                    outbound: false,
                    read: false,
                    attachments: vec![],
                    html: None,
                },
            )
            .unwrap()
    });
    let mut r = 0usize;
    time("re-ingest batch of 500 known msgs", 10.min(runs), || {
        r += 1;
        let batch: Vec<IncomingMessage> = (0..500)
            .map(|i| IncomingMessage {
                external_id: format!("m{}", (r * 500 + i) % msgs),
                thread_key: "t0".into(),
                thread_title: "Thread 0".into(),
                participants: vec!["person0-0@x".into()],
                sender_name: "x".into(),
                sender_handle: "x".into(),
                sent_at: 1,
                subject: None,
                body: String::new(),
                outbound: false,
                read: true,
                attachments: vec![],
                html: None,
            })
            .collect();
        store.ingest_batch("demo-mail", AccountKind::Email, &batch).unwrap()
    });
}
