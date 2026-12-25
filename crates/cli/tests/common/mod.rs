#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

mod imap_server;
pub use imap_server::*;

use birdsong_core::{Account, AccountKind, IncomingMessage, Store};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub const NOW: i64 = 1_794_322_800_000;
pub const MIN: i64 = 60_000;
pub const HOUR: i64 = 60 * MIN;
pub const DAY: i64 = 24 * HOUR;

pub static WRITES: AtomicUsize = AtomicUsize::new(0);

pub fn writes() -> usize {
    WRITES.load(Ordering::SeqCst)
}

pub fn support(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Birdsong")
}

fn apple(ms: i64) -> i64 {
    (ms / 1000 - 978_307_200) * 1_000_000_000
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn msg(ext: &str, thread: &str, title: &str, who: (&str, &str), at: i64, subject: Option<&str>, body: &str, outbound: bool, read: bool) -> IncomingMessage {
    IncomingMessage {
        external_id: ext.into(),
        thread_key: thread.into(),
        thread_title: title.into(),
        participants: vec![who.1.into()],
        sender_name: who.0.into(),
        sender_handle: who.1.into(),
        sent_at: at,
        subject: subject.map(str::to_string),
        body: body.into(),
        outbound,
        read,
        ..Default::default()
    }
}

pub fn build_store(home: &Path, now: i64) {
    let dir = support(home);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("birdsong.sqlite")).unwrap();
    store
        .upsert_account(&Account { id: "work".into(), kind: AccountKind::Email, label: "Work".into(), self_handle: "me@work.example".into(), color_hex: "#2383E2".into() })
        .unwrap();
    store
        .upsert_account(&Account { id: "beeper".into(), kind: AccountKind::Matrix, label: "Beeper".into(), self_handle: "@me:beeper.com".into(), color_hex: "#4DAB6D".into() })
        .unwrap();
    let ann = ("Ann Lee", "ann@client.example");
    let me = ("Me", "me@work.example");
    store
        .ingest_batch(
            "work",
            AccountKind::Email,
            &[
                msg("<m1@client.example>", "<m1@client.example>", "Quarterly invoice", ann, now - 2 * HOUR, Some("Quarterly invoice"), "Hi, the quarterly invoice is attached. Please confirm by Friday.", false, false),
                msg("<m2@work.example>", "<m1@client.example>", "Quarterly invoice", me, now - HOUR, Some("Re: Quarterly invoice"), "Thanks, will check the invoice today.", true, true),
                msg("<m3@news.example>", "<m3@news.example>", "Weekly digest", ("news@news.example", "news@news.example"), now - 3 * DAY, Some("Weekly digest"), "Nothing about money here.", false, true),
            ],
        )
        .unwrap();
    let sam = ("Sam Rivera", "@sam:beeper.com");
    store
        .ingest_batch(
            "beeper",
            AccountKind::Matrix,
            &[
                msg("$e1", "!room1:beeper.com", "Sam Rivera", sam, now - 30 * MIN, None, "did the invoice land?", false, false),
                msg("$e2", "!room1:beeper.com", "Sam Rivera", ("Me", "@me:beeper.com"), now - 20 * MIN, None, "yes, paying it today", true, true),
                msg("$e3", "!room2:beeper.com", "Book Club", ("Priya", "@priya:beeper.com"), now - DAY - HOUR, None, "Next book: Dune. Bring snacks", false, false),
            ],
        )
        .unwrap();
}

pub fn build_imessage(home: &Path, now: i64) {
    let dir = home.join("Library/Messages");
    std::fs::create_dir_all(&dir).unwrap();
    let db = Connection::open(dir.join("chat.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
        CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT, chat_identifier TEXT, display_name TEXT, service_name TEXT);
        CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
        CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
        CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT, text TEXT, attributedBody BLOB, date INTEGER,
          is_from_me INTEGER, is_read INTEGER, handle_id INTEGER, cache_has_attachments INTEGER, associated_message_type INTEGER,
          associated_message_guid TEXT, associated_message_emoji TEXT);
        CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, filename TEXT, transfer_name TEXT, mime_type TEXT, total_bytes INTEGER);
        CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
        INSERT INTO handle VALUES (1, '+15550100'), (2, '+15550111');
        INSERT INTO chat VALUES (1, 'iMessage;-;+15550100', '+15550100', '', 'iMessage'),
                                (2, 'iMessage;-;+15550111', '+15550111', '', 'SMS'),
                                (3, 'iMessage;+;chat123', 'chat123', 'Climbing crew', 'iMessage');
        INSERT INTO chat_handle_join VALUES (1, 1), (2, 2), (3, 1), (3, 2);
        INSERT INTO attachment VALUES (1, '~/Library/Messages/Attachments/ab/IMG_0001.jpeg', 'IMG_0001.jpeg', 'image/jpeg', 1234);
        INSERT INTO message_attachment_join VALUES (3, 1);",
    )
    .unwrap();
    let mut blob = b"streamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString".to_vec();
    blob.extend_from_slice(&[0x01, 0x94, 0x84, 0x01, 0x2B]);
    let body = b"Friday dinner works";
    blob.push(body.len() as u8);
    blob.extend_from_slice(body);
    blob.extend_from_slice(&[0x86, 0x84]);
    let rows: Vec<(i64, &str, Option<&str>, Option<Vec<u8>>, i64, i64, i64, i64, i64, i64)> = vec![
        (1, "g1", Some("Dinner on Friday?"), None, now - 3 * HOUR, 0, 1, 1, 0, 0),
        (2, "g2", Some("sounds good"), None, now - 150 * MIN, 1, 1, 0, 0, 0),
        (3, "g3", None, None, now - 2 * HOUR, 0, 0, 1, 1, 0),
        (4, "g4", None, Some(blob), now - 26 * HOUR, 0, 1, 2, 0, 0),
        (5, "g5", Some("unrelated"), None, now - 25 * HOUR, 0, 0, 2, 0, 0),
        (6, "g6", Some("invoice for the gym?"), None, now - 5 * DAY, 0, 1, 2, 0, 0),
        (7, "g7", Some("Loved “Dinner on Friday?”"), None, now - 140 * MIN, 1, 1, 0, 0, 2000),
    ];
    for r in rows {
        db.execute(
            "INSERT INTO message (ROWID, guid, text, attributedBody, date, is_from_me, is_read, handle_id, cache_has_attachments, associated_message_type) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![r.0, r.1, r.2, r.3, apple(r.4), r.5, r.6, r.7, r.8, r.9],
        )
        .unwrap();
    }
    db.execute_batch("INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (1, 3), (2, 4), (2, 5), (3, 6), (1, 7);").unwrap();

    let ab = home.join("Library/Application Support/AddressBook/Sources/ABC-123");
    std::fs::create_dir_all(&ab).unwrap();
    let c = Connection::open(ab.join("AddressBook-v22.abcddb")).unwrap();
    c.execute_batch(
        "CREATE TABLE ZABCDRECORD (Z_PK INTEGER PRIMARY KEY, ZFIRSTNAME TEXT, ZLASTNAME TEXT, ZORGANIZATION TEXT, ZTHUMBNAILIMAGEDATA BLOB);
        CREATE TABLE ZABCDPHONENUMBER (ZOWNER INTEGER, ZFULLNUMBER TEXT);
        CREATE TABLE ZABCDEMAILADDRESS (ZOWNER INTEGER, ZADDRESS TEXT);
        INSERT INTO ZABCDRECORD VALUES (1, 'Test', 'Person', NULL, NULL);
        INSERT INTO ZABCDPHONENUMBER VALUES (1, '+1 555 0100');",
    )
    .unwrap();
}

pub fn build_big_imessage(home: &Path, now: i64, chats: i64, messages: i64) {
    let dir = home.join("Library/Messages");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("chat.db");
    let _ = std::fs::remove_file(&path);
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
        CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT UNIQUE, chat_identifier TEXT, display_name TEXT, service_name TEXT);
        CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER, UNIQUE(chat_id, handle_id));
        CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER, message_date INTEGER DEFAULT 0, PRIMARY KEY (chat_id, message_id));
        CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT UNIQUE, text TEXT, attributedBody BLOB, date INTEGER,
          is_from_me INTEGER, is_read INTEGER, handle_id INTEGER, cache_has_attachments INTEGER, associated_message_type INTEGER,
          associated_message_guid TEXT, associated_message_emoji TEXT);
        CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, filename TEXT, transfer_name TEXT, mime_type TEXT, total_bytes INTEGER);
        CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER, UNIQUE(message_id, attachment_id));
        CREATE INDEX chat_message_join_idx_message_date_id_chat_id ON chat_message_join(chat_id, message_date, message_id);
        CREATE INDEX chat_message_join_idx_message_date_and_id ON chat_message_join(message_date, message_id);
        CREATE INDEX chat_message_join_idx_message_id_only ON chat_message_join(message_id);
        CREATE INDEX chat_message_join_idx_chat_id ON chat_message_join(chat_id);
        CREATE INDEX chat_handle_join_idx_handle_id ON chat_handle_join(handle_id);
        CREATE INDEX message_attachment_join_idx_message_id ON message_attachment_join(message_id);
        CREATE INDEX message_idx_date ON message(date);
        CREATE INDEX message_idx_handle ON message(handle_id, date);
        CREATE INDEX message_idx_is_read ON message(is_read, is_from_me);
        CREATE INDEX handle_idx_id ON handle(id, rowid);",
    )
    .unwrap();
    let tx = db.unchecked_transaction().unwrap();
    let handles = chats.max(1);
    for h in 1..=handles {
        tx.execute("INSERT INTO handle VALUES (?1, ?2)", params![h, format!("+1555{h:07}")]).unwrap();
    }
    for c in 1..=chats {
        let group = c % 10 == 0;
        let guid = if group { format!("iMessage;+;chat{c}") } else { format!("iMessage;-;+1555{:07}", (c - 1) % handles + 1) };
        let display = if group { format!("Group {c}") } else { String::new() };
        tx.execute("INSERT INTO chat VALUES (?1, ?2, ?3, ?4, 'iMessage')", params![c, guid, guid, display]).unwrap();
        let members = if group { 3 } else { 1 };
        for k in 0..members {
            tx.execute("INSERT OR IGNORE INTO chat_handle_join VALUES (?1, ?2)", params![c, (c - 1 + k * 7) % handles + 1]).unwrap();
        }
    }
    let span = 365 * DAY;
    for j in 1..=messages {
        let chat = if j % 2 == 0 { 1 + (j * 7919) % chats } else { 1 + j % 20.min(chats) };
        let date = now - span + span * j / messages;
        let tapback = j % 20 == 0;
        let from_me = j % 3 == 0;
        let read = from_me || j % 10 != 0;
        let has_file = j % 50 == 0;
        tx.execute(
            "INSERT INTO message (ROWID, guid, text, attributedBody, date, is_from_me, is_read, handle_id, cache_has_attachments, associated_message_type)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                j,
                format!("msg-{j}"),
                if has_file { None } else { Some(format!("message {j} about lunch plans and the weekly invoice")) },
                apple(date),
                from_me,
                read,
                (chat - 1) % handles + 1,
                has_file,
                if tapback { 2000 } else { 0 }
            ],
        )
        .unwrap();
        tx.execute("INSERT INTO chat_message_join VALUES (?1, ?2, ?3)", params![chat, j, apple(date)]).unwrap();
        if has_file {
            tx.execute("INSERT INTO attachment VALUES (?1, ?2, ?3, 'image/jpeg', 1000)", params![j, format!("~/a/{j}.jpg"), format!("{j}.jpg")]).unwrap();
            tx.execute("INSERT INTO message_attachment_join VALUES (?1, ?1)", params![j]).unwrap();
        }
    }
    tx.commit().unwrap();
    db.execute_batch("ANALYZE;").unwrap();
}

pub fn write_config(home: &Path, imap_port: u16) {
    let cfg = json!({"accounts": [
        {"id": "work", "kind": "imap", "label": "Work", "address": "me@work.example",
         "imap": {"host": "127.0.0.1", "port": imap_port, "user": "me@work.example", "password": "pw"},
         "smtp": {"host": "127.0.0.1", "port": 1, "user": "me@work.example"}},
        {"id": "old", "kind": "imap", "label": "Old", "address": "me@old.example",
         "imap": {"host": "127.0.0.1", "port": imap_port, "user": "me@old.example", "password": "pw"}},
        {"id": "beeper", "kind": "beeper", "label": "Beeper", "address": "beeper"}
    ]});
    std::fs::write(support(home).join("config.json"), serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
}

pub fn build_all(home: &Path, now: i64, imap_port: u16) {
    build_store(home, now);
    build_imessage(home, now);
    write_config(home, imap_port);
}

fn respond(mut s: TcpStream, status: &str, body: &str) {
    let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

pub fn beeper_chats(now: i64) -> Value {
    json!([
        {"id": "!room1:beeper.com", "network": "WhatsApp", "title": "Sam Rivera", "lastActivity": iso(now - 20 * MIN), "unreadCount": 1,
         "participants": {"items": [{"fullName": "Alex Li", "isSelf": true}, {"fullName": "Sam Rivera", "isSelf": false}]}},
        {"id": "!room2:beeper.com", "network": "Messenger", "title": "Book Club", "lastActivity": iso(now - DAY - HOUR), "unreadCount": 0,
         "participants": {"items": [{"username": "priya"}]}},
        {"id": "!dc1:beeper.com", "network": "Discord", "title": "Gaming", "lastActivity": iso(now - 2 * DAY), "unreadCount": 0}
    ])
}

pub fn spawn_beeper(now: i64) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap_or(0);
            let mut authed = false;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if h.to_ascii_lowercase().starts_with("authorization: bearer test-token") {
                    authed = true;
                }
            }
            if !first.starts_with("GET ") {
                WRITES.fetch_add(1, Ordering::SeqCst);
            }
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            if !authed {
                respond(stream, "401 Unauthorized", "{\"error\":\"bad token\"}");
                continue;
            }
            let route = path.split('?').next().unwrap_or("");
            let chats = beeper_chats(now);
            let body = match route {
                "/v1/accounts" => json!([
                    {"accountID": "wa", "network": "WhatsApp", "user": {"fullName": "Alex Li"}, "status": "connected"},
                    {"accountID": "dc", "network": "Discord", "user": {"username": "chang"}, "status": "connected"}
                ]),
                "/v1/chats" => json!({"items": chats, "hasMore": false}),
                "/v1/chats/!room1:beeper.com" => chats[0].clone(),
                "/v1/chats/!room2:beeper.com" => chats[1].clone(),
                "/v1/chats/!dc1:beeper.com" => chats[2].clone(),
                "/v1/chats/!room1:beeper.com/messages" => json!({"items": [
                    {"id": "m3", "senderName": "Me", "isSender": true, "timestamp": iso(now - 20 * MIN), "text": "yes, paying it today"},
                    {"id": "m1", "senderName": "Sam Rivera", "timestamp": iso(now - 2 * DAY), "text": "lunch?"},
                    {"id": "m2", "senderName": "Sam Rivera", "timestamp": iso(now - 30 * MIN), "text": "did the invoice land?",
                     "attachments": [{"type": "img", "fileName": "receipt.png"}, {}]}
                ]}),
                _ => {
                    respond(stream, "404 Not Found", "{\"error\":\"no such chat\"}");
                    continue;
                }
            };
            respond(stream, "200 OK", &body.to_string());
        }
    });
    port
}

pub fn mail_source(uid: i64) -> Vec<u8> {
    match uid {
        10 => b"From: \"Ann Lee\" <Ann@Client.example>\r\nTo: me@work.example\r\nSubject: Quarterly invoice\r\nDate: Tue, 10 Nov 2026 13:00:00 +0000\r\nMessage-ID: <m1@client.example>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHi,\r\nthe quarterly invoice is attached.\r\n\r\nPlease confirm by Friday.\r\n".to_vec(),
        11 => b"From: Bob Stone <bob@vendor.example>\r\nReply-To: billing@vendor.example\r\nTo: me@work.example, ann@client.example\r\nCc: carol@vendor.example\r\nSubject: =?utf-8?Q?Caf=C3=A9_order?=\r\nDate: Mon, 9 Nov 2026 09:30:00 -0500\r\nMessage-ID: <b11@vendor.example>\r\nReferences: <root@vendor.example>\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nYour caf=C3=A9 order [View](https://vendor.example/orders/123456789012345678901234567890) is ready.=\r\n Pick up &amp; enjoy.\r\n--b1\r\nContent-Type: text/html\r\n\r\n<p>ignored</p>\r\n--b1--\r\n".to_vec(),
        12 => b"From: news@news.example\r\nTo: me@work.example\r\nSubject: Weekly digest\r\nDate: Wed, 15 Jan 2025 08:00:00 +0000\r\nMessage-ID: <m3@news.example>\r\nContent-Type: multipart/mixed; boundary=\"zz\"\r\n\r\n--zz\r\nContent-Type: text/html; charset=iso-8859-1\r\n\r\n<html><style>p{}</style><p>Caf\xe9 news</p><br>Line two</html>\r\n--zz\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"digest.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--zz--\r\n".to_vec(),
        _ => vec![],
    }
}

pub struct Env {
    pub home: tempfile::TempDir,
    pub beeper_port: u16,
    pub imap_port: u16,
}

impl Env {
    pub fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let imap_port = spawn_imap();
        let beeper_port = spawn_beeper(NOW);
        build_all(home.path(), NOW, imap_port);
        Self { home, beeper_port, imap_port }
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_birdsong"));
        c.args(args)
            .env_clear()
            .env("HOME", self.home.path())
            .env("PATH", "/usr/bin:/bin")
            .env("TZ", "UTC")
            .env("BIRDSONG_NOW_MS", NOW.to_string())
            .env("BEEPER_TOKEN", "test-token")
            .env("BIRDSONG_BEEPER_URL", format!("http://127.0.0.1:{}", self.beeper_port))
            .env("BIRDSONG_IMAP_INSECURE_LOCAL", "1")
            .env("BIRDSONG_NO_EVENTKIT", "1")
            .env("BIRDSONG_NO_KEYCHAIN", "1");
        c
    }

    pub fn cli(&self, args: &[&str]) -> (i32, String, String) {
        let out = self.command(args).stdin(Stdio::null()).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    pub fn mcp_raw(&self, input: &[u8]) -> Vec<Value> {
        self.mcp_raw_with(&["mcp"], input)
    }

    pub fn mcp_raw_with(&self, args: &[&str], input: &[u8]) -> Vec<Value> {
        let mut child = self.command(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let data = input.to_vec();
        let writer = thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        writer.join().unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "mcp exited with {status}");
        out.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    pub fn mcp(&self, requests: &[Value]) -> Vec<Value> {
        let mut input = String::new();
        for r in requests {
            input.push_str(&r.to_string());
            input.push('\n');
        }
        self.mcp_raw(input.as_bytes())
    }

    pub fn call(&self, name: &str, args: Value) -> (String, bool) {
        self.call_with(&["mcp"], name, args)
    }

    /// A tool call on a server started with `args` (for example `mcp --allow-mark-read`).
    pub fn call_with(&self, server: &[&str], name: &str, args: Value) -> (String, bool) {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
        let replies = self.mcp_raw_with(server, format!("{request}\n").as_bytes());
        let r = &replies[0]["result"];
        (r["content"][0]["text"].as_str().unwrap().to_string(), r["isError"].as_bool().unwrap_or(false))
    }

    pub fn store(&self) -> Store {
        Store::open(support(self.home.path()).join("birdsong.sqlite")).unwrap()
    }
}
