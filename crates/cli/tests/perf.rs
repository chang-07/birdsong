#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
mod common;

use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use serde_json::json;

fn big_mail(uid: i64, attachment: usize) -> Vec<u8> {
    let mut s = format!(
        "From: Sender {uid} <s{uid}@example.test>\r\nTo: me@work.example\r\nSubject: Report {uid}\r\nDate: Tue, 10 Nov 2026 13:00:00 +0000\r\nMessage-ID: <big{uid}@example.test>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"bb\"\r\n\r\n--bb\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello, report number {uid} is attached.\r\n--bb\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"r{uid}.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\n"
    );
    let line = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0\r\n";
    while s.len() < attachment {
        s.push_str(line);
    }
    s.push_str("--bb--\r\n");
    s.into_bytes()
}

fn big_boxes(count: i64, attachment: usize) -> Mailboxes {
    let msgs: Arc<Vec<FakeMail>> = Arc::new(
        (1..=count)
            .map(|uid| FakeMail { uid, flags: if uid % 3 == 0 || uid < 10 { String::new() } else { "\\Seen".into() }, source: big_mail(uid, attachment) })
            .collect(),
    );
    Arc::new(move |_user: &str| (*msgs).clone())
}

fn mail_env(boxes: Mailboxes, delay: Duration) -> (Env, Arc<ImapStats>) {
    let env = Env::new();
    let (port, stats) = spawn_imap_with(boxes, delay);
    write_config(env.home.path(), port);
    (env, stats)
}

fn run(env: &Env, args: &[&str]) -> (String, Duration) {
    let t = Instant::now();
    let out = env.command(args).stdin(Stdio::null()).output().unwrap();
    (String::from_utf8_lossy(&out.stdout).into_owned(), t.elapsed())
}

#[test]
fn list_mail_peeks_instead_of_downloading_attachments() {
    let (env, stats) = mail_env(big_boxes(40, 200_000), Duration::ZERO);
    let (out, _) = run(&env, &["mail", "--account", "work", "--limit", "5"]);
    assert!(out.starts_with("## account=work  me@work.example\nuid 40 · today 13:00 · Sender 40 <s40@example.test> — Report 40\n    Hello, report number 40 is attached.\n● uid 39 "), "{out}");
    assert_eq!(out.lines().filter(|l| l.contains("Hello, report number")).count(), 5);
    assert!(stats.commands().iter().all(|c| !c.to_ascii_uppercase().contains("BODY.PEEK[]")), "{:?}", stats.commands());
    assert!(stats.bytes() < 200_000, "downloaded {} bytes", stats.bytes());
}

#[test]
fn previews_cut_inside_a_long_style_block_are_refetched_whole() {
    let style = format!("<style>{}</style>", ".c{color:red}\r\n".repeat(4000));
    let html = format!(
        "From: News <n@example.test>\r\nSubject: Sale\r\nDate: Tue, 10 Nov 2026 13:00:00 +0000\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><head>{style}</head><body><p>Real words here</p></body></html>\r\n"
    );
    let msgs = Arc::new(vec![
        FakeMail { uid: 1, flags: "\\Seen".into(), source: big_mail(1, 300_000) },
        FakeMail { uid: 2, flags: "\\Seen".into(), source: html.into_bytes() },
    ]);
    let (env, stats) = mail_env(Arc::new(move |_: &str| (*msgs).clone()), Duration::ZERO);
    let (out, _) = run(&env, &["mail", "--account", "work"]);
    assert!(out.contains("uid 2 · today 13:00 · News <n@example.test> — Sale\n    Real words here\n"), "{out}");
    assert!(out.contains("Hello, report number 1 is attached."), "{out}");
    let full: Vec<String> = stats.commands().into_iter().filter(|c| c.contains("BODY.PEEK[]")).collect();
    assert_eq!(full, vec!["UID FETCH 2 (UID FLAGS BODY.PEEK[])".to_string()]);
}

#[test]
fn unread_mail_comes_from_search_not_the_newest_window() {
    let (env, stats) = mail_env(big_boxes(200, 2_000), Duration::ZERO);
    let (out, _) = run(&env, &["mail", "--account", "work", "--unread", "--limit", "50"]);
    assert_eq!(stats.count("UID SEARCH UNSEEN"), 1);
    assert!(out.contains("● uid 51 · "), "unread mail older than the newest window is listed: {out}");
    assert!(!out.contains("uid 48 "));
    assert!(!out.contains("uid 199 "), "read mail is not listed");
    assert_eq!(out.lines().filter(|l| l.starts_with("● uid")).count(), 50);
}

#[test]
fn read_mail_by_message_id_opens_the_owning_account_first() {
    let env = Env::new();
    let (port, stats) = spawn_imap_with(
        Arc::new(|user: &str| {
            if user == "me@old.example" {
                return vec![];
            }
            (10..=12).map(|uid| FakeMail { uid, flags: "\\Seen".into(), source: mail_source(uid) }).collect()
        }),
        Duration::ZERO,
    );
    let cfg = json!({"accounts": [
        {"id": "old", "kind": "imap", "label": "Old", "address": "me@old.example",
         "imap": {"host": "127.0.0.1", "port": port, "user": "me@old.example", "password": "pw"}},
        {"id": "work", "kind": "imap", "label": "Work", "address": "me@work.example",
         "imap": {"host": "127.0.0.1", "port": port, "user": "me@work.example", "password": "pw"},
         "smtp": {"host": "127.0.0.1", "port": 1, "user": "me@work.example"}}
    ]});
    std::fs::write(support(env.home.path()).join("config.json"), cfg.to_string()).unwrap();
    let (text, is_err) = env.call("read_mail", json!({"message_id": "<m1@client.example>"}));
    assert!(!is_err, "{text}");
    assert!(text.starts_with("account=work uid=10\n"), "{text}");
    assert_eq!(stats.count("LOGIN"), 1, "{:?}", stats.commands());
    stats.reset();
    let (text, is_err) = env.call("draft_email_reply", json!({"message_id": "<m1@client.example>", "body": "ok"}));
    assert!(!is_err, "{text}");
    assert_eq!(stats.count("LOGIN"), 1, "{:?}", stats.commands());
    stats.reset();
    let (text, _) = env.call("read_mail", json!({"message_id": "<b11@vendor.example>"}));
    assert!(text.starts_with("account=work uid=11"), "unknown to the store still falls back to every account: {text}");
    assert_eq!(stats.count("LOGIN"), 2);
}

#[test]
fn imessage_chat_lookup_by_guid_finds_old_chats() {
    let env = Env::new();
    build_big_imessage(env.home.path(), NOW, 2100, 6000);
    let db = rusqlite::Connection::open(env.home.path().join("Library/Messages/chat.db")).unwrap();
    for c in 1..=2100 {
        let id = 100_000 + c;
        db.execute(
            "INSERT INTO message (ROWID, guid, text, date, is_from_me, is_read, handle_id, cache_has_attachments, associated_message_type) VALUES (?1, ?2, 'old news', ?3, 0, 1, 1, 0, 0)",
            rusqlite::params![id, format!("old-{c}"), 1_000_000_000_000_000i64 - (c * 1_000_000_000)],
        )
        .unwrap();
        db.execute("INSERT INTO chat_message_join (chat_id, message_id) VALUES (?1, ?2)", rusqlite::params![c, id]).unwrap();
    }
    let oldest: String = db
        .query_row(
            "SELECT c.guid FROM chat c JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID JOIN message m ON m.ROWID = cmj.message_id
             GROUP BY c.ROWID ORDER BY MAX(m.date) DESC LIMIT 1 OFFSET 2050",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let (out, _) = run(&env, &["read", &oldest, "--limit", "1"]);
    let first = out.lines().next().unwrap_or_default();
    assert!(first.contains(&format!("[iMessage] id={oldest}")), "{out}");
    assert!(out.contains("old news"), "{out}");
}

fn best_of(env: &Env, args: &[&str], n: usize) -> Duration {
    (0..n).map(|_| run(env, args).1).min().unwrap()
}

#[test]
#[ignore]
fn bench_imessage() {
    let env = Env::new();
    let t = Instant::now();
    build_big_imessage(env.home.path(), NOW, 2000, 50_000);
    println!("fixture built in {:?}", t.elapsed());
    let busy = "iMessage;-;+15550000005";
    for args in [
        vec!["chats", "--source", "imessage", "--limit", "25"],
        vec!["chats", "--source", "imessage", "--limit", "100"],
        vec!["read", busy, "--limit", "30"],
        vec!["draft", busy, "hi"],
        vec!["search", "invoice", "--source", "chats", "--limit", "20"],
    ] {
        println!("{:<55} {:>8.1} ms", args.join(" "), best_of(&env, &args, 5).as_secs_f64() * 1000.0);
    }
}

#[test]
#[ignore]
fn bench_list_mail() {
    let (env, stats) = mail_env(big_boxes(300, 512 * 1024), Duration::from_millis(25));
    for args in [vec!["mail", "--limit", "15"], vec!["mail", "--unread", "--limit", "15"], vec!["mail-read", "work", "150"]] {
        stats.reset();
        let (_, took) = run(&env, &args);
        let cmds = stats.commands();
        println!(
            "{:<32} {:>8.1} ms  {:>3} IMAP commands  {:>4} connections  {:>10} bytes",
            args.join(" "),
            took.as_secs_f64() * 1000.0,
            cmds.len(),
            stats.connections.load(std::sync::atomic::Ordering::SeqCst),
            stats.bytes()
        );
    }
}

#[test]
#[ignore]
fn bench_imessage_queries() {
    let home = tempfile::tempdir().unwrap();
    build_big_imessage(home.path(), NOW, 2000, 50_000);
    let path = home.path().join("Library/Messages/chat.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    let time = |label: &str, f: &dyn Fn() -> usize| {
        let best = (0..5)
            .map(|_| {
                let t = Instant::now();
                let n = f();
                (t.elapsed(), n)
            })
            .min()
            .unwrap();
        println!("{label:<45} {:>8.2} ms  ({} rows)", best.0.as_secs_f64() * 1000.0, best.1);
    };
    let count = |sql: &str| db.prepare(sql).unwrap().query_map([], |_| Ok(())).unwrap().count();
    let list = "SELECT c.ROWID, c.guid, MAX(m.date), SUM(CASE WHEN m.is_read = 0 AND m.is_from_me = 0 THEN 1 ELSE 0 END) FROM chat c
        JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID JOIN message m ON m.ROWID = cmj.message_id GROUP BY c.ROWID ORDER BY MAX(m.date) DESC";
    time("chat list GROUP BY (limit 25)", &|| count(&format!("{list} LIMIT 25")));
    let top: Vec<(i64, String)> =
        db.prepare(&format!("{list} LIMIT 25")).unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    let ids: Vec<String> = top.iter().map(|t| t.0.to_string()).collect();
    let guids: Vec<String> = top.iter().map(|t| format!("'{}'", t.1)).collect();
    time("handles: 25 queries", &|| {
        top.iter().map(|(id, _)| count(&format!("SELECT h.id FROM chat_handle_join chj JOIN handle h ON h.ROWID = chj.handle_id WHERE chj.chat_id = {id}"))).sum()
    });
    time("handles: 1 query", &|| {
        count(&format!("SELECT chj.chat_id, h.id FROM chat_handle_join chj JOIN handle h ON h.ROWID = chj.handle_id WHERE chj.chat_id IN ({})", ids.join(",")))
    });
    time("snippets: 25 connections + queries", &|| {
        top.iter()
            .map(|(_, g)| {
                let c = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
                let sql = format!(
                    "SELECT m.ROWID FROM chat c JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID JOIN message m ON m.ROWID = cmj.message_id
                     LEFT JOIN handle h ON h.ROWID = m.handle_id WHERE c.guid = '{g}' AND m.ROWID > 0 AND m.associated_message_type = 0 ORDER BY m.date DESC LIMIT 1"
                );
                c.prepare(&sql).unwrap().query_map([], |_| Ok(())).unwrap().count()
            })
            .sum()
    });
    time("snippets: 1 window query", &|| {
        count(&format!(
            "SELECT guid FROM (SELECT c.guid AS guid, ROW_NUMBER() OVER (PARTITION BY c.ROWID ORDER BY m.date DESC) AS rn FROM chat c
             JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID JOIN message m ON m.ROWID = cmj.message_id LEFT JOIN handle h ON h.ROWID = m.handle_id
             WHERE c.guid IN ({}) AND m.associated_message_type = 0) WHERE rn = 1",
            guids.join(",")
        ))
    });
    for (label, order) in [("snippets: 1 query, newest by message.date", "m.date DESC"), ("snippets: 1 query, newest by message_date index", "cmj.message_date DESC")] {
        time(label, &|| {
            count(&format!(
                "SELECT latest.guid, m.ROWID FROM (SELECT c.guid AS guid, (SELECT cmj.message_id FROM chat_message_join cmj JOIN message m ON m.ROWID = cmj.message_id
                 WHERE cmj.chat_id = c.ROWID AND m.associated_message_type = 0 ORDER BY {order} LIMIT 1) AS mid FROM chat c WHERE c.guid IN ({})) AS latest
                 JOIN message m ON m.ROWID = latest.mid",
                guids.join(",")
            ))
        });
    }
    let g = &top[24].1;
    time("chat(guid): GROUP BY LIMIT 2000 then scan", &|| count(&format!("{list} LIMIT 2000")));
    time("chat(guid): WHERE guid = ?", &|| {
        count(&format!(
            "SELECT c.ROWID, MAX(m.date) FROM chat c JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID JOIN message m ON m.ROWID = cmj.message_id
             WHERE c.guid = '{g}' GROUP BY c.ROWID"
        ))
    });
}
