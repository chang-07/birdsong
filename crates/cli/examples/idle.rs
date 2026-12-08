//! Headless idle benchmark (it lives in the CLI crate only so a release build
//! doesn't need GPUI): what Birdsong's sync side costs while it sits in the
//! background with its window closed.
//!
//! Boots the Engine the way `main.rs` does (same runtime, same Store) against a
//! throwaway `BIRDSONG_HOME`, with demo accounts, an iMessage connector watching a
//! fake `chat.db` and an Apple Mail connector reading a fake Envelope Index. A small
//! consumer stands in for the app's Model: it debounces engine events by 120 ms and
//! recomputes the feed on every change, as the app does with no window open.
//!
//! After a warm-up it measures for `IDLE_SECS` and prints one JSON line: CPU time,
//! idle wakeups (`ri_pkg_idle_wkups + ri_interrupt_wkups`), context switches,
//! physical footprint, thread count (min/max sampled every 5 s), engine events
//! and the WAL size.
//!
//! ```text
//! PERF_DB=/tmp/perf.sqlite cargo run --release -p birdsong-core --example perf  # seeds a db
//! IDLE_DB=/tmp/perf.sqlite IDLE_SECS=60 cargo run --release -p birdsong-cli --example idle
//! ```
//!
//! Knobs: `IDLE_DB` (a seeded store to copy in; otherwise an empty one),
//! `IDLE_SECS` (60), `IDLE_WARMUP` (8), `IDLE_DEMO_EVERY` (seconds between live demo
//! messages, 0 = none), `IDLE_IMSG_EVERY` (seconds between messages written into the
//! fake chat.db, 0 = none), `IDLE_BROWSE` (threads to open and search before idling,
//! as a session's browsing would), `IDLE_WORKERS`/`IDLE_KEEPALIVE` (try another runtime
//! shape), `IDLE_LABEL`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::print_stdout)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use birdsong_core::{Account, AccountConfig, AccountKind, Engine, EngineEvent, FeedQuery, Store};
use birdsong_local::contacts::ContactBook;
use birdsong_local::{IMessageConnector, IMessageReader};
use birdsong_mail::applemail::AppleMailConnector;

#[derive(Clone, Copy, Default)]
struct Sample {
    footprint: u64,
    cpu_us: u64,
    wakeups: u64,
    csw: u64,
    threads: i32,
}

fn sample() -> Sample {
    let mut s = Sample::default();
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        if libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast()) == 0 {
            s.footprint = info.ri_phys_footprint;
            s.wakeups = info.ri_pkg_idle_wkups + info.ri_interrupt_wkups;
        }
        let mut ru: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut ru) == 0 {
            let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
            s.cpu_us = us(ru.ru_utime) + us(ru.ru_stime);
            s.csw = (ru.ru_nvcsw + ru.ru_nivcsw) as u64;
        }
        let mut task: libc::proc_taskinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
        if libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, (&raw mut task).cast(), size) == size {
            s.threads = task.pti_threadnum;
        }
    }
    s
}

fn env_f(key: &str, default: f64) -> f64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

const IMSG_SCHEMA: &str = "
CREATE TABLE handle (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, service TEXT);
CREATE TABLE chat (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, chat_identifier TEXT,
    service_name TEXT, display_name TEXT);
CREATE TABLE message (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, text TEXT,
    attributedBody BLOB, handle_id INTEGER DEFAULT 0, date INTEGER, is_from_me INTEGER DEFAULT 0,
    is_read INTEGER DEFAULT 0, cache_has_attachments INTEGER DEFAULT 0, associated_message_guid TEXT,
    associated_message_type INTEGER DEFAULT 0, associated_message_emoji TEXT,
    date_delivered INTEGER DEFAULT 0, date_read INTEGER DEFAULT 0, thread_originator_guid TEXT);
CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER, UNIQUE(chat_id, handle_id));
CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER, message_date INTEGER DEFAULT 0,
    PRIMARY KEY (chat_id, message_id));
CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT, filename TEXT, mime_type TEXT,
    transfer_name TEXT, total_bytes INTEGER DEFAULT 0);
CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER, UNIQUE(message_id, attachment_id));
CREATE INDEX chat_message_join_idx_message_date_id_chat_id ON chat_message_join(chat_id, message_date, message_id);
CREATE INDEX chat_message_join_idx_message_id_only ON chat_message_join(message_id);
CREATE INDEX message_idx_date ON message(date);
CREATE INDEX message_idx_is_read ON message(is_read, is_from_me);
CREATE INDEX message_idx_associated_message2 ON message(associated_message_guid) WHERE associated_message_guid IS NOT NULL;
";

/// Apple's epoch (2001-01-01) in nanoseconds, the way chat.db stores dates.
fn apple_now() -> i64 {
    (birdsong_core::now_millis() - 978_307_200_000) * 1_000_000
}

fn fake_chat_db(path: &Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(path).unwrap();
    db.pragma_update(None, "journal_mode", "wal").unwrap();
    db.execute_batch(IMSG_SCHEMA).unwrap();
    let now = apple_now();
    for c in 0..20i64 {
        db.execute("INSERT INTO handle (id, service) VALUES (?1, 'iMessage')", [format!("+1555010{c:04}")]).unwrap();
        let h = db.last_insert_rowid();
        db.execute(
            "INSERT INTO chat (guid, chat_identifier, service_name, display_name) VALUES (?1, ?2, 'iMessage', NULL)",
            [format!("iMessage;-;+1555010{c:04}"), format!("+1555010{c:04}")],
        )
        .unwrap();
        let chat = db.last_insert_rowid();
        db.execute("INSERT INTO chat_handle_join VALUES (?1, ?2)", [chat, h]).unwrap();
        for m in 0..50i64 {
            let date = now - (c * 50 + 49 - m) * 60_000_000_000;
            db.execute(
                "INSERT INTO message (guid, text, handle_id, date, is_from_me, is_read) VALUES (?1, ?2, ?3, ?4, ?5, 1)",
                rusqlite::params![format!("G-{c}-{m}"), format!("message {m} in chat {c}"), h, date, m % 3 == 0],
            )
            .unwrap();
            let id = db.last_insert_rowid();
            db.execute("INSERT INTO chat_message_join VALUES (?1, ?2, ?3)", [chat, id, date]).unwrap();
        }
    }
    db
}

fn fake_apple_mail(root: &Path) {
    let data = root.join("MailData");
    std::fs::create_dir_all(&data).unwrap();
    let db = rusqlite::Connection::open(data.join("Envelope Index")).unwrap();
    db.pragma_update(None, "journal_mode", "wal").unwrap();
    db.execute_batch(
        "CREATE TABLE mailboxes (ROWID INTEGER PRIMARY KEY, url TEXT);
         CREATE TABLE subjects (ROWID INTEGER PRIMARY KEY, subject TEXT);
         CREATE TABLE addresses (ROWID INTEGER PRIMARY KEY, address TEXT, comment TEXT);
         CREATE TABLE summaries (ROWID INTEGER PRIMARY KEY, summary TEXT);
         CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY, message INTEGER, address INTEGER, type INTEGER, position INTEGER);
         CREATE TABLE message_global_data (ROWID INTEGER PRIMARY KEY, message_id_header TEXT);
         CREATE TABLE messages (ROWID INTEGER PRIMARY KEY, conversation_id INTEGER, mailbox INTEGER, sender INTEGER,
            subject_prefix TEXT, subject INTEGER, summary INTEGER, date_received INTEGER, date_sent INTEGER,
            read INTEGER, deleted INTEGER, global_message_id INTEGER);
         INSERT INTO mailboxes VALUES (1, 'imap://A/INBOX'), (2, 'imap://A/Sent%20Messages');
         INSERT INTO subjects VALUES (1, 'Lunch Thursday?');
         INSERT INTO addresses VALUES (1, 'sam@example.com', 'Sam Rivera'), (2, 'me@example.com', 'Me');
         INSERT INTO summaries VALUES (1, 'are you free thursday');
         INSERT INTO message_global_data VALUES (1, '<m1@example.com>');
         INSERT INTO messages VALUES (10, 77, 1, 1, '', 1, 1, strftime('%s','now') - 60, 0, 0, 0, 1);
         INSERT INTO recipients VALUES (1, 10, 2, 0, 0);",
    )
    .unwrap();
}

fn demo(id: &str, kind: &str, every: f64) -> AccountConfig {
    serde_json::from_value(serde_json::json!({
        "id": id, "kind": "demo", "label": id, "address": format!("me@{id}.example"),
        "presentsAs": kind, "liveInterval": every,
    }))
    .unwrap()
}

#[derive(Default)]
struct Counts {
    changed: AtomicU64,
    status: AtomicU64,
    reloads: AtomicU64,
}

fn main() {
    let home = tempfile::tempdir().unwrap();
    // SAFETY: set before any other thread exists.
    unsafe { std::env::set_var("BIRDSONG_HOME", home.path()) };
    let support = birdsong_core::paths::support_dir();
    assert!(support.starts_with(home.path()), "refusing to run outside the temp dir");
    birdsong_core::storage::ensure_private_dir(&support).unwrap();
    let db_path = birdsong_core::paths::database();
    if let Ok(seed) = std::env::var("IDLE_DB") {
        std::fs::copy(&seed, &db_path).unwrap();
    }
    let secs = env_f("IDLE_SECS", 60.0);
    let warmup = env_f("IDLE_WARMUP", 8.0);
    let demo_every = env_f("IDLE_DEMO_EVERY", 0.0);
    let imsg_every = env_f("IDLE_IMSG_EVERY", 0.0);
    let label = std::env::var("IDLE_LABEL").unwrap_or_else(|_| "run".into());

    let chat_db = home.path().join("chat.db");
    let writer = fake_chat_db(&chat_db);
    let mail_root = home.path().join("Mail");
    fake_apple_mail(&mail_root);

    let launched = Instant::now();
    // IDLE_WORKERS / IDLE_KEEPALIVE try other runtime shapes; unset = the app's.
    let rt = match std::env::var("IDLE_WORKERS").ok().and_then(|v| v.parse::<usize>().ok()) {
        Some(n) => tokio::runtime::Builder::new_multi_thread()
            .worker_threads(n)
            .thread_keep_alive(Duration::from_secs_f64(env_f("IDLE_KEEPALIVE", 10.0)))
            .enable_all()
            .build()
            .unwrap(),
        None => birdsong_core::runtime::build("birdsong-sync").unwrap(),
    };
    let store = Arc::new(Store::open(&db_path).unwrap());
    let (engine, mut events) =
        Engine::new(store.clone(), rt.handle().clone(), Box::new(|c: &AccountConfig| birdsong_local::connector(c)));
    for (id, kind) in [("demo-mail", "email"), ("demo-chat", "matrix")] {
        engine.register(&demo(id, kind, if demo_every > 0.0 { demo_every } else { -1.0 })).unwrap();
    }
    let imsg = Account {
        id: "imessage".into(),
        kind: AccountKind::Matrix,
        label: "iMessage".into(),
        self_handle: "me".into(),
        color_hex: "#34C759".into(),
    };
    let reader = IMessageReader::with_contacts(&chat_db, ContactBook::from_names(HashMap::new()));
    engine.register_connector(Arc::new(IMessageConnector::with_reader(imsg, reader, Duration::from_secs(5), 60))).unwrap();
    let mail = Account {
        id: "applemail".into(),
        kind: AccountKind::Email,
        label: "Apple Mail".into(),
        self_handle: "me@example.com".into(),
        color_hex: "#2383E2".into(),
    };
    engine.register_connector(Arc::new(AppleMailConnector::with_root(mail, mail_root))).unwrap();
    engine.start_all();

    // Stand-in for the app's Model pump: debounce 120 ms, then recompute the feed.
    let counts = Arc::new(Counts::default());
    {
        let (counts, store) = (counts.clone(), store.clone());
        rt.spawn(async move {
            while let Some(first) = events.recv().await {
                let mut changed = false;
                let take = |ev: EngineEvent, changed: &mut bool| match ev {
                    EngineEvent::Changed(_) => {
                        counts.changed.fetch_add(1, Ordering::Relaxed);
                        *changed = true;
                    }
                    EngineEvent::Status { .. } => {
                        counts.status.fetch_add(1, Ordering::Relaxed);
                    }
                };
                take(first, &mut changed);
                tokio::time::sleep(Duration::from_millis(120)).await;
                while let Ok(ev) = events.try_recv() {
                    take(ev, &mut changed);
                }
                if changed {
                    counts.reloads.fetch_add(1, Ordering::Relaxed);
                    let s = store.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let feed = s.feed(&FeedQuery { limit: 600, ..Default::default() });
                        let _ = s.counts();
                        feed.map(|f| f.len())
                    })
                    .await;
                }
            }
        });
    }

    // Fake Messages.app: a new inbound iMessage every IDLE_IMSG_EVERY seconds.
    if imsg_every > 0.0 {
        std::thread::spawn(move || {
            let mut n = 0u64;
            loop {
                std::thread::sleep(Duration::from_secs_f64(imsg_every));
                n += 1;
                let date = apple_now();
                writer
                    .execute(
                        "INSERT INTO message (guid, text, handle_id, date, is_from_me, is_read) VALUES (?1, 'live', 1, ?2, 0, 0)",
                        rusqlite::params![format!("LIVE-{n}"), date],
                    )
                    .unwrap();
                let id = writer.last_insert_rowid();
                writer.execute("INSERT INTO chat_message_join VALUES (1, ?1, ?2)", [id, date]).unwrap();
            }
        });
    } else {
        drop(writer);
    }

    // A session's worth of browsing before the window closes: open the busiest
    // threads and run searches from three threads at once, the way the UI reads.
    let browse = env_f("IDLE_BROWSE", 0.0) as usize;
    if browse > 0 {
        let ids: Vec<String> = store
            .feed(&FeedQuery { limit: 600, ..Default::default() })
            .unwrap()
            .into_iter()
            .map(|f| f.conversation.id)
            .take(browse)
            .collect();
        let ids = Arc::new(ids);
        let workers: Vec<_> = (0..3)
            .map(|k| {
                let (store, ids) = (store.clone(), ids.clone());
                std::thread::spawn(move || {
                    for (i, id) in ids.iter().enumerate().filter(|(i, _)| i % 3 == k) {
                        let _ = store.conversation(id);
                        let _ = store.search(["meeting", "invoice", "lunch", "budget"][i % 4], 80);
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().unwrap();
        }
    }
    let browsed = sample().footprint;

    std::thread::sleep(Duration::from_secs_f64(warmup));
    let start = sample();
    let (c0, s0, r0) =
        (counts.changed.load(Ordering::Relaxed), counts.status.load(Ordering::Relaxed), counts.reloads.load(Ordering::Relaxed));
    let t0 = Instant::now();
    let (mut tmin, mut tmax) = (start.threads, start.threads);
    while t0.elapsed().as_secs_f64() < secs {
        // The sampler's own wakeups (12 a minute) are in the totals; they are the
        // same in every run.
        std::thread::sleep(Duration::from_secs(5).min(Duration::from_secs_f64((secs - t0.elapsed().as_secs_f64()).max(0.01))));
        let t = sample().threads;
        tmin = tmin.min(t);
        tmax = tmax.max(t);
    }
    let end = sample();
    let wall = t0.elapsed().as_secs_f64();
    let wal = std::fs::metadata(db_path.with_extension("sqlite-wal")).map(|m| m.len()).unwrap_or(0);
    println!(
        "{{\"label\":\"{label}\",\"secs\":{wall:.0},\"cpu_ms\":{:.1},\"cpu_pct\":{:.3},\"wakeups_per_min\":{:.1},\"csw_per_min\":{:.1},\
         \"footprint_mb\":{:.1},\"threads_min\":{tmin},\"threads_max\":{tmax},\"changed\":{},\"status\":{},\"reloads\":{},\"wal_kb\":{},\"browsed_mb\":{:.1},\"sqlite_heap_mb\":{:.1},\"boot_s\":{:.1}}}",
        (end.cpu_us - start.cpu_us) as f64 / 1e3,
        (end.cpu_us - start.cpu_us) as f64 / 1e4 / wall,
        (end.wakeups - start.wakeups) as f64 * 60.0 / wall,
        (end.csw - start.csw) as f64 * 60.0 / wall,
        end.footprint as f64 / 1_048_576.0,
        counts.changed.load(Ordering::Relaxed) - c0,
        counts.status.load(Ordering::Relaxed) - s0,
        counts.reloads.load(Ordering::Relaxed) - r0,
        wal / 1024,
        browsed as f64 / 1_048_576.0,
        unsafe { rusqlite::ffi::sqlite3_memory_used() } as f64 / 1_048_576.0,
        launched.elapsed().as_secs_f64() - wall,
    );
    engine.stop_all();
    drop(rt);
}
