#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use birdsong_core::{
    AccountConfig, Connector, ConnectorState, Context, EngineEvent, FeedQuery, MailEnvelope, Store,
};
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::connector::{CURSOR_HTML_BACKFILL, CURSOR_LASTUID, CURSOR_UIDVALIDITY, ImapConnector};
use crate::credentials::tests::MemorySecrets;
use crate::credentials::{ResolvedSecret, SecretStore};
use crate::imap::ImapClient;
use crate::net::Security;

struct Msg {
    uid: u32,
    flags: Vec<String>,
    raw: Vec<u8>,
}

#[derive(Default)]
struct Mailbox {
    validity: u32,
    next_uid: u32,
    msgs: Vec<Msg>,
    log: Vec<String>,
    no_idle: bool,
    /// Untagged `* LIST` lines returned for `LIST "" "*"`.
    list: Vec<String>,
    /// (mailbox, flags, message) for each accepted APPEND.
    appended: Vec<(String, String, Vec<u8>)>,
    refuse_append: bool,
    sent_bytes: usize,
    /// Answer BODYSTRUCTURE with BAD, like a server that lacks it.
    no_bodystructure: bool,
    /// Sections answered with NIL, like a server that lost them.
    nil_sections: Vec<String>,
    /// Send unsolicited FETCH responses alongside BODYSTRUCTURE answers.
    unsolicited: bool,
}

/// One MIME part of a test message, split the way an IMAP server would.
struct Node {
    header: Vec<u8>,
    body: Vec<u8>,
    ctype: String,
    params: Vec<(String, String)>,
    disposition: Option<(String, Vec<(String, String)>)>,
    encoding: String,
    children: Vec<Node>,
}

fn header_params(value: &str) -> (String, Vec<(String, String)>) {
    let mut parts = value.split(';');
    let head = parts.next().unwrap_or_default().trim().to_lowercase();
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().trim_matches('"').to_string()))
        .collect();
    (head, params)
}

fn node(raw: &[u8], default_type: &str) -> Node {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |i| i + 4);
    let (header, body) = (raw[..split].to_vec(), raw[split.min(raw.len())..].to_vec());
    let headers = crate::mime::parse_headers(&header);
    let get = |n: &str| headers.get(n).and_then(|v| v.last()).cloned();
    let (ctype, params) = get("content-type").map_or((default_type.to_string(), vec![]), |v| header_params(&v));
    let disposition = get("content-disposition").map(|v| header_params(&v));
    let encoding = get("content-transfer-encoding").unwrap_or_else(|| "7bit".into()).to_lowercase();
    let mut children = vec![];
    if ctype.starts_with("multipart/") {
        let boundary = params.iter().find(|(k, _)| k == "boundary").map(|(_, v)| v.clone()).unwrap();
        let delim = format!("--{boundary}");
        let text = String::from_utf8_lossy(&body).into_owned();
        let segments: Vec<&str> = text.split(&delim).collect();
        for seg in &segments[1..] {
            if seg.starts_with("--") {
                break;
            }
            let seg = seg.strip_prefix("\r\n").unwrap_or(seg);
            let seg = seg.strip_suffix("\r\n").unwrap_or(seg);
            children.push(node(seg.as_bytes(), "text/plain"));
        }
    }
    Node { header, body, ctype, params, disposition, encoding, children }
}

fn quoted_params(p: &[(String, String)]) -> String {
    if p.is_empty() {
        return "NIL".into();
    }
    format!("({})", p.iter().map(|(k, v)| format!("\"{}\" \"{v}\"", k.to_uppercase())).collect::<Vec<_>>().join(" "))
}

fn bodystructure(n: &Node) -> String {
    let (ty, sub) = n.ctype.split_once('/').unwrap();
    if !n.children.is_empty() {
        let kids: String = n.children.iter().map(bodystructure).collect();
        return format!("({kids} \"{}\" {} NIL NIL NIL)", sub.to_uppercase(), quoted_params(&n.params));
    }
    let lines = if ty == "text" { format!(" {}", n.body.split(|b| *b == b'\n').count()) } else { String::new() };
    let dsp = n.disposition.as_ref().map_or("NIL".into(), |(d, p)| format!("(\"{}\" {})", d.to_uppercase(), quoted_params(p)));
    format!(
        "(\"{}\" \"{}\" {} NIL NIL \"{}\" {}{lines} NIL {dsp} NIL NIL)",
        ty.to_uppercase(),
        sub.to_uppercase(),
        quoted_params(&n.params),
        n.encoding.to_uppercase(),
        n.body.len()
    )
}

fn sections(n: &Node, prefix: &str, out: &mut std::collections::HashMap<String, Vec<u8>>) {
    for (i, c) in n.children.iter().enumerate() {
        let s = if prefix.is_empty() { (i + 1).to_string() } else { format!("{prefix}.{}", i + 1) };
        out.insert(format!("{s}.MIME"), c.header.clone());
        out.insert(s.clone(), c.body.clone());
        sections(c, &s, out);
    }
}

/// BODYSTRUCTURE and the fetchable sections of a raw test message.
fn structure(raw: &[u8]) -> (String, std::collections::HashMap<String, Vec<u8>>) {
    let root = node(raw, "text/plain");
    let mut out = std::collections::HashMap::new();
    out.insert("HEADER".to_string(), root.header.clone());
    sections(&root, "", &mut out);
    (bodystructure(&root), out)
}

impl Mailbox {
    fn add(&mut self, raw: Vec<u8>, seen: bool) -> u32 {
        self.next_uid += 1;
        let flags = if seen { vec!["\\Seen".to_string()] } else { vec![] };
        self.msgs.push(Msg { uid: self.next_uid, flags, raw });
        self.next_uid
    }
}

fn email(id: &str, refs: &[&str], from: &str, subject: &str, body: &str) -> Vec<u8> {
    let mut h = format!(
        "From: {from}\r\nTo: me@example.test\r\nSubject: {subject}\r\nDate: Tue, 3 Nov 2026 10:00:00 +0000\r\nMessage-ID: {id}\r\n"
    );
    if let Some(last) = refs.last() {
        h.push_str(&format!("In-Reply-To: {last}\r\nReferences: {}\r\n", refs.join(" ")));
    }
    format!("{h}Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n").into_bytes()
}

fn seq_set(spec: &str, max: u32) -> Vec<u32> {
    let val = |s: &str| if s == "*" { max } else { s.parse().unwrap_or(0) };
    let mut out = Vec::new();
    for part in spec.split(',') {
        match part.split_once(':') {
            Some((a, b)) => {
                let (a, b) = (val(a), val(b));
                out.extend(a.min(b)..=a.max(b));
            }
            None => out.push(val(part)),
        }
    }
    out
}

async fn fake_imap(state: Arc<Mutex<Mailbox>>, push: Arc<Notify>) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let state = state.clone();
            let push = push.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"* OK fake imap ready\r\n").await.unwrap();
                while let Ok(Some(line)) = lines.next_line().await {
                    let (tag, rest) = line.split_once(' ').unwrap_or((&line, ""));
                    state.lock().log.push(rest.to_string());
                    let upper = rest.to_uppercase();
                    let mut out: Vec<u8> = Vec::new();
                    if upper.starts_with("LOGIN") {
                        if rest.contains("\"pw\"") {
                            out.extend(format!("{tag} OK logged in\r\n").bytes());
                        } else {
                            out.extend(format!("{tag} NO bad password\r\n").bytes());
                        }
                    } else if upper.starts_with("SELECT") {
                        let s = state.lock();
                        out.extend(
                            format!(
                                "* {} EXISTS\r\n* OK [UIDVALIDITY {}] ok\r\n* OK [UIDNEXT {}] next\r\n{tag} OK [READ-WRITE] done\r\n",
                                s.msgs.len(),
                                s.validity,
                                s.next_uid + 1
                            )
                            .bytes(),
                        );
                    } else if upper.starts_with("FETCH") || upper.starts_with("UID FETCH") {
                        let by_uid = upper.starts_with("UID");
                        let spec = rest.split(' ').nth(if by_uid { 2 } else { 1 }).unwrap().to_string();
                        let s = state.lock();
                        let max = if by_uid { s.msgs.last().map_or(0, |m| m.uid) } else { s.msgs.len() as u32 };
                        for n in seq_set(&spec, max) {
                            let found = if by_uid {
                                s.msgs.iter().enumerate().find(|(_, m)| m.uid == n)
                            } else {
                                s.msgs.get((n as usize).wrapping_sub(1)).map(|m| (n as usize - 1, m))
                            };
                            if let (Some((i, m)), true) = (found, upper.contains("BODYSTRUCTURE")) {
                                if s.no_bodystructure {
                                    continue;
                                }
                                let (bs, _) = structure(&m.raw);
                                if s.unsolicited {
                                    out.extend(b"* 40 FETCH (UID 37 FLAGS (\\Seen))\r\n");
                                    out.extend(format!("* {} FETCH (UID {} FLAGS (\\Seen))\r\n", i + 1, m.uid).bytes());
                                }
                                out.extend(
                                    format!("* {} FETCH (UID {} FLAGS ({}) BODYSTRUCTURE {bs})\r\n", i + 1, m.uid, m.flags.join(" "))
                                        .bytes(),
                                );
                            } else if let (Some((i, m)), true) = (found, upper.contains("BODY.PEEK[") && !upper.contains("BODY.PEEK[]") && !upper.contains("HEADER.FIELDS")) {
                                let (_, sections) = structure(&m.raw);
                                out.extend(format!("* {} FETCH (UID {}", i + 1, m.uid).bytes());
                                for name in rest.split("BODY.PEEK[").skip(1).filter_map(|x| x.split(']').next()) {
                                    if s.nil_sections.iter().any(|n| n == name) {
                                        out.extend(format!(" BODY[{name}] NIL").bytes());
                                        continue;
                                    }
                                    let data = sections.get(name).cloned().unwrap_or_default();
                                    out.extend(format!(" BODY[{name}] {{{}}}\r\n", data.len()).bytes());
                                    out.extend(data);
                                }
                                out.extend(b")\r\n");
                            } else if let (Some((i, m)), true) = (found, upper.contains("HEADER.FIELDS")) {
                                let text = String::from_utf8_lossy(&m.raw).into_owned();
                                let fields: Vec<String> = upper
                                    .split("HEADER.FIELDS (")
                                    .nth(1)
                                    .and_then(|r| r.split(')').next())
                                    .unwrap_or("MESSAGE-ID")
                                    .split(' ')
                                    .map(|f| format!("{}:", f.to_lowercase()))
                                    .collect();
                                let mut header: String = text
                                    .split("\r\n")
                                    .take_while(|l| !l.is_empty())
                                    .filter(|l| fields.iter().any(|f| l.to_lowercase().starts_with(f.as_str())))
                                    .map(|l| format!("{l}\r\n"))
                                    .collect();
                                header.push_str("\r\n");
                                out.extend(
                                    format!(
                                        "* {} FETCH (UID {} FLAGS ({}) BODY[HEADER.FIELDS ({})] {{{}}}\r\n{header})\r\n",
                                        i + 1,
                                        m.uid,
                                        m.flags.join(" "),
                                        fields.iter().map(|f| f.trim_end_matches(':').to_uppercase()).collect::<Vec<_>>().join(" "),
                                        header.len()
                                    )
                                    .bytes(),
                                );
                            } else if let Some((i, m)) = found {
                                out.extend(
                                    format!(
                                        "* {} FETCH (UID {} FLAGS ({}) BODY[] {{{}}}\r\n",
                                        i + 1,
                                        m.uid,
                                        m.flags.join(" "),
                                        m.raw.len()
                                    )
                                    .bytes(),
                                );
                                out.extend(&m.raw);
                                out.extend(b")\r\n");
                            }
                        }
                        if upper.contains("BODYSTRUCTURE") && s.no_bodystructure {
                            out.clear();
                            out.extend(format!("{tag} BAD BODYSTRUCTURE not supported\r\n").bytes());
                        } else {
                            out.extend(format!("{tag} OK fetched\r\n").bytes());
                        }
                    } else if upper == "UID SEARCH ALL" {
                        let s = state.lock();
                        let all: Vec<String> = s.msgs.iter().map(|m| m.uid.to_string()).collect();
                        out.extend(format!("* SEARCH {}\r\n{tag} OK\r\n", all.join(" ")).bytes());
                    } else if upper.starts_with("LIST ") {
                        let s = state.lock();
                        for l in &s.list {
                            out.extend(format!("{l}\r\n").bytes());
                        }
                        out.extend(format!("{tag} OK listed\r\n").bytes());
                    } else if upper.starts_with("APPEND ") {
                        let size: usize = rest.rsplit('{').next().unwrap().trim_end_matches('}').parse().unwrap();
                        let (refuse, mailbox, flags) = {
                            let s = state.lock();
                            let mailbox = rest.split('"').nth(1).unwrap_or_default().to_string();
                            let flags = rest.split(['(', ')']).nth(1).unwrap_or_default().to_string();
                            (s.refuse_append, mailbox, flags)
                        };
                        if refuse {
                            out.extend(format!("{tag} NO [OVERQUOTA] no room\r\n").bytes());
                        } else {
                            w.write_all(b"+ go ahead\r\n").await.unwrap();
                            let mut data = Vec::new();
                            while data.len() < size + 2 {
                                let Ok(Some(l)) = lines.next_line().await else { return };
                                data.extend(l.as_bytes());
                                data.extend(b"\r\n");
                            }
                            data.truncate(size);
                            state.lock().appended.push((mailbox, flags, data));
                            out.extend(format!("{tag} OK [APPENDUID 1 1] appended\r\n").bytes());
                        }
                    } else if upper.starts_with("UID SEARCH UID") {
                        let spec = rest.split(' ').nth(3).unwrap();
                        let s = state.lock();
                        let max = s.msgs.last().map_or(0, |m| m.uid);
                        let wanted = seq_set(spec, max);
                        let hits: Vec<String> =
                            s.msgs.iter().filter(|m| wanted.contains(&m.uid)).map(|m| m.uid.to_string()).collect();
                        out.extend(format!("* SEARCH {}\r\n{tag} OK\r\n", hits.join(" ")).bytes());
                    } else if upper.starts_with("UID SEARCH HEADER MESSAGE-ID") {
                        let id = rest.rsplit(' ').next().unwrap().trim_matches('"');
                        let s = state.lock();
                        let needle = format!("Message-ID: {id}\r\n");
                        let hits: Vec<String> = s
                            .msgs
                            .iter()
                            .filter(|m| String::from_utf8_lossy(&m.raw).contains(&needle))
                            .map(|m| m.uid.to_string())
                            .collect();
                        out.extend(format!("* SEARCH {}\r\n{tag} OK\r\n", hits.join(" ")).bytes());
                    } else if upper.starts_with("UID STORE") {
                        let spec = rest.split(' ').nth(2).unwrap();
                        let mut s = state.lock();
                        let max = s.msgs.last().map_or(0, |m| m.uid);
                        let wanted = seq_set(spec, max);
                        let silent = upper.contains(".SILENT");
                        for (i, m) in s.msgs.iter_mut().enumerate().filter(|(_, m)| wanted.contains(&m.uid)) {
                            if !m.flags.iter().any(|f| f == "\\Seen") {
                                m.flags.push("\\Seen".into());
                            }
                            if !silent {
                                out.extend(format!("* {} FETCH (UID {} FLAGS ({}))\r\n", i + 1, m.uid, m.flags.join(" ")).bytes());
                            }
                        }
                        out.extend(format!("{tag} OK stored\r\n").bytes());
                    } else if upper == "IDLE" && state.lock().no_idle {
                        out.extend(format!("{tag} BAD IDLE not supported\r\n").bytes());
                    } else if upper == "NOOP" {
                        out.extend(format!("{tag} OK\r\n").bytes());
                    } else if upper == "IDLE" {
                        w.write_all(b"+ idling\r\n").await.unwrap();
                        loop {
                            tokio::select! {
                                l = lines.next_line() => {
                                    match l {
                                        Ok(Some(l)) if l == "DONE" => break,
                                        Ok(Some(_)) => {}
                                        _ => return,
                                    }
                                }
                                _ = push.notified() => {
                                    let n = state.lock().msgs.len();
                                    w.write_all(format!("* {n} EXISTS\r\n").as_bytes()).await.unwrap();
                                }
                            }
                        }
                        out.extend(format!("{tag} OK idle done\r\n").bytes());
                    } else if upper == "LOGOUT" {
                        let _ = w.write_all(format!("* BYE\r\n{tag} OK\r\n").as_bytes()).await;
                        return;
                    } else {
                        out.extend(format!("{tag} BAD unknown\r\n").bytes());
                    }
                    state.lock().sent_bytes += out.len();
                    if w.write_all(&out).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

#[derive(Default)]
struct SmtpLog {
    commands: Vec<String>,
    data: String,
}

async fn fake_smtp(log: Arc<Mutex<SmtpLog>>) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { return };
            let log = log.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"220 fake smtp\r\n").await.unwrap();
                while let Ok(Some(line)) = lines.next_line().await {
                    log.lock().commands.push(line.clone());
                    let reply: &[u8] = if line.starts_with("EHLO") {
                        b"250-fake\r\n250-SIZE 1000\r\n250 AUTH PLAIN XOAUTH2\r\n"
                    } else if let Some(p) = line.strip_prefix("AUTH PLAIN ") {
                        let d = base64::engine::general_purpose::STANDARD.decode(p).unwrap();
                        if d == b"\0me@example.test\0pw" { b"235 ok\r\n" } else { b"535 no\r\n" }
                    } else if line.starts_with("MAIL FROM") || line.starts_with("RCPT TO") {
                        b"250 ok\r\n"
                    } else if line == "DATA" {
                        w.write_all(b"354 go\r\n").await.unwrap();
                        let mut data = String::new();
                        while let Ok(Some(l)) = lines.next_line().await {
                            if l == "." {
                                break;
                            }
                            data.push_str(&l);
                            data.push('\n');
                        }
                        log.lock().data = data;
                        b"250 queued\r\n"
                    } else if line == "QUIT" {
                        let _ = w.write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        b"500 what\r\n"
                    };
                    if w.write_all(reply).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

fn config(imap_port: u16, smtp_port: u16, backfill: i64) -> AccountConfig {
    serde_json::from_value(serde_json::json!({
        "id": "test-acct", "kind": "imap", "label": "Test", "address": "me@example.test",
        "displayName": "Me Example", "auth": "password",
        "imap": {"host": "127.0.0.1", "port": imap_port, "user": "me@example.test"},
        "smtp": {"host": "127.0.0.1", "port": smtp_port, "user": "me@example.test"},
        "mailbox": "INBOX", "backfill": backfill
    }))
    .unwrap()
}

fn secrets() -> Arc<dyn SecretStore> {
    let s = MemorySecrets::default();
    s.set("test-acct.imap", "pw").unwrap();
    s.set("test-acct.smtp", "pw").unwrap();
    Arc::new(s)
}

struct Harness {
    store: Arc<Store>,
    connector: Arc<ImapConnector>,
    task: tokio::task::JoinHandle<()>,
    _rx: UnboundedReceiver<EngineEvent>,
}

fn start(store: Arc<Store>, cfg: &AccountConfig) -> Harness {
    let connector = Arc::new(ImapConnector::new(cfg, secrets()).unwrap().plaintext_for_tests());
    store.upsert_account(&cfg.account()).unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = Context::new(store.clone(), &cfg.account(), tx);
    let c = connector.clone();
    let task = tokio::spawn(async move {
        let _ = c.run(ctx).await;
    });
    Harness { store, connector, task, _rx: rx }
}

/// In-memory test stores use shared-cache locking, so a poll that lands mid-write gets
/// "table is locked". Count that poll as zero; `eventually` polls again.
fn message_count(store: &Store) -> usize {
    let Ok(feed) = store.feed(&FeedQuery { limit: 1000, ..Default::default() }) else { return 0 };
    feed.iter().map(|f| store.conversation(&f.conversation.id).ok().flatten().map_or(0, |c| c.1.len())).sum()
}

async fn eventually(what: &str, f: impl Fn() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_idle_mark_read_send_and_resume() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 777, ..Default::default() }));
    {
        let mut m = mailbox.lock();
        m.add(email("<old@x.test>", &[], "Old <old@example.test>", "Old news", "too old"), true);
        m.add(email("<root@x.test>", &[], "Ada Example <ada@example.test>", "Lunch plans", "Lunch on Friday?"), true);
        m.add(
            email("<r1@x.test>", &["<root@x.test>"], "Bob <bob@example.test>", "Re: Lunch plans", "Works for me"),
            false,
        );
        m.add(email("<solo@x.test>", &[], "Cy <cy@example.test>", "Invoice", "Attached"), false);
    }
    let push = Arc::new(Notify::new());
    let imap_port = fake_imap(mailbox.clone(), push.clone()).await;
    let smtp_log = Arc::new(Mutex::new(SmtpLog::default()));
    let smtp_port = fake_smtp(smtp_log.clone()).await;
    let cfg = config(imap_port, smtp_port, 3);
    let store = Arc::new(Store::in_memory().unwrap());

    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&h.store) == 3).await;
    eventually("idle", || mailbox.lock().log.iter().any(|l| l == "IDLE")).await;
    let cursor = |k: &str| store.sync_state("test-acct", k).unwrap();
    assert_eq!(cursor(CURSOR_UIDVALIDITY).as_deref(), Some("777"));
    assert_eq!(cursor(CURSOR_LASTUID).as_deref(), Some("4"));
    assert_eq!(cursor(CURSOR_HTML_BACKFILL).as_deref(), Some("1"));

    let lunch = store.conversation_by_external("test-acct", "<root@x.test>").unwrap().expect("thread by root id");
    assert_eq!(lunch.title, "Lunch plans");
    assert_eq!(lunch.unread_count, 1);
    assert!(lunch.participants.contains(&"bob@example.test".to_string()));
    assert!(store.conversation_by_external("test-acct", "<old@x.test>").unwrap().is_none());

    mailbox.lock().add(
        email("<r2@x.test>", &["<root@x.test>", "<r1@x.test>"], "Ada Example <ada@example.test>", "Re: Lunch plans", "Great"),
        false,
    );
    push.notify_waiters();
    eventually("live message", || message_count(&h.store) == 4).await;
    assert_eq!(cursor(CURSOR_LASTUID).as_deref(), Some("5"));

    h.connector.mark_read(&lunch).await.unwrap();
    eventually("seen flags", || {
        let m = mailbox.lock();
        [2u32, 3, 5].iter().all(|u| m.msgs.iter().any(|x| x.uid == *u && x.flags.contains(&"\\Seen".to_string())))
    })
    .await;

    h.connector.send(&lunch, "See you there.\n.\nBye", None).await.unwrap();
    {
        let log = smtp_log.lock();
        assert!(log.commands.contains(&"MAIL FROM:<me@example.test>".to_string()));
        assert!(log.commands.contains(&"RCPT TO:<ada@example.test>".to_string()));
        // Only the newest message's sender, not everyone who was ever on the thread.
        assert!(!log.commands.contains(&"RCPT TO:<bob@example.test>".to_string()));
        assert!(!log.commands.iter().any(|c| c.contains("RCPT TO:<me@example.test>")));
        assert!(log.data.contains("Subject: Re: Lunch plans\n"));
        assert!(log.data.contains("In-Reply-To: <r2@x.test>\n"));
        assert!(log.data.contains("References: <root@x.test> <r1@x.test> <r2@x.test>\n"));
        assert!(log.data.contains("From: Me Example <me@example.test>\n"));
        assert!(log.data.contains("\n..\n"), "dot-stuffed: {}", log.data);
    }
    let (_, msgs) = store.conversation(&lunch.id).unwrap().unwrap();
    let echo = msgs.iter().find(|m| m.outbound).expect("local echo");
    assert_eq!(echo.body, "See you there.\n.\nBye");
    assert!(echo.external_id.ends_with("@example.test>"), "message id uses the sender domain");

    let env = MailEnvelope {
        to: vec!["new@example.test".into()],
        cc: vec!["cc@example.test".into()],
        subject: "Fresh topic".into(),
        in_reply_to: None,
        references: vec![],
    };
    h.connector.send(&lunch, "Hello", Some(&env)).await.unwrap();
    {
        let log = smtp_log.lock();
        assert!(log.commands.contains(&"RCPT TO:<cc@example.test>".to_string()));
        assert!(log.data.contains("Subject: Fresh topic\n"));
        assert!(log.data.contains("Cc: cc@example.test\n"));
        assert!(!log.data.contains("In-Reply-To"));
    }
    let empty = MailEnvelope { subject: "x".into(), ..Default::default() };
    assert!(h.connector.send(&lunch, "x", Some(&empty)).await.is_err());

    h.task.abort();
    let before = mailbox.lock().log.len();
    mailbox.lock().add(email("<late@x.test>", &[], "Dee <dee@example.test>", "Later", "while offline"), false);
    let h2 = start(store.clone(), &cfg);
    eventually("resume", || store.conversation_by_external("test-acct", "<late@x.test>").unwrap().is_some()).await;
    let log: Vec<String> = mailbox.lock().log[before..].to_vec();
    assert!(log.iter().any(|l| l == "UID SEARCH UID 6:*"), "{log:?}");
    assert!(!log.iter().any(|l| l.starts_with("FETCH")), "no sequence backfill on resume: {log:?}");
    assert_eq!(cursor(CURSOR_LASTUID).as_deref(), Some("6"));
    h2.task.abort();
}

#[tokio::test]
async fn uidvalidity_change_rebackfills() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 1, ..Default::default() }));
    mailbox.lock().add(email("<a@x.test>", &[], "A <a@example.test>", "A", "a"), false);
    let push = Arc::new(Notify::new());
    let port = fake_imap(mailbox.clone(), push).await;
    let cfg = config(port, 1, 10);
    let store = Arc::new(Store::in_memory().unwrap());
    store.upsert_account(&cfg.account()).unwrap();
    store.set_sync_state("test-acct", CURSOR_UIDVALIDITY, "999").unwrap();
    store.set_sync_state("test-acct", CURSOR_LASTUID, "500").unwrap();
    let h = start(store.clone(), &cfg);
    eventually("rebackfill", || message_count(&store) == 1).await;
    eventually("cursor reset", || store.sync_state("test-acct", CURSOR_LASTUID).unwrap().as_deref() == Some("1")).await;
    assert_eq!(store.sync_state("test-acct", CURSOR_UIDVALIDITY).unwrap().as_deref(), Some("1"));
    h.task.abort();
}

#[tokio::test]
async fn wrong_password_reports_error_without_crashing() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 1, ..Default::default() }));
    let port = fake_imap(mailbox, Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 10);
    let bad = MemorySecrets::default();
    bad.set("test-acct.imap", "wrong").unwrap();
    let connector = Arc::new(ImapConnector::new(&cfg, Arc::new(bad)).unwrap().plaintext_for_tests());
    let store = Arc::new(Store::in_memory().unwrap());
    store.upsert_account(&cfg.account()).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = Context::new(store, &cfg.account(), tx);
    let c = connector.clone();
    let task = tokio::spawn(async move { c.run(ctx).await });
    let detail = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(EngineEvent::Status { state: ConnectorState::Error, detail, .. }) = rx.recv().await {
                return detail.unwrap_or_default();
            }
        }
    })
    .await
    .unwrap();
    assert!(detail.contains("login failed"), "{detail}");
    assert!(!task.is_finished());
    task.abort();
}

async fn scripted(script: &'static [u8]) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let _ = sock.write_all(script).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    port
}

#[tokio::test]
async fn hostile_servers_produce_errors() {
    for script in [
        &b"garbage\r\n"[..],
        b"* OK hi\r\n* 1 FETCH (BODY[] {99999999999999})\r\n",
        b"* OK hi\r\n* 1 FETCH (BODY[] {50})\r\nshort",
        b"* OK hi\r\n* 1 FETCH (BODY[] {184467440737095516150})\r\n",
        b"* OK hi\r\n",
        b"",
    ] {
        let port = scripted(script).await;
        let outcome = async {
            let mut c = ImapClient::connect("127.0.0.1", port, Security::Plain).await?;
            c.select("INBOX").await?;
            anyhow::Ok(())
        };
        let r = tokio::time::timeout(Duration::from_secs(5), outcome).await;
        assert!(matches!(r, Ok(Err(_))), "script {:?} should fail cleanly", String::from_utf8_lossy(script));
    }
    assert!(ImapClient::connect("", 993, Security::Plain).await.is_err());
    assert!(ImapClient::connect("127.0.0.1", 0, Security::Plain).await.is_err());
}

#[tokio::test]
async fn account_test_reports_receive_and_send() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 1, ..Default::default() }));
    mailbox.lock().add(email("<a@x.test>", &[], "A <a@example.test>", "A", "a"), false);
    let imap_port = fake_imap(mailbox, Arc::new(Notify::new())).await;
    let smtp_port = fake_smtp(Arc::new(Mutex::new(SmtpLog::default()))).await;
    let cfg = config(imap_port, smtp_port, 10);
    let ok = crate::setup::test_mail_with(
        cfg.imap.as_ref().unwrap(),
        cfg.smtp.as_ref(),
        "INBOX",
        &ResolvedSecret::Password("pw".into()),
        Some(Security::Plain),
    )
    .await;
    assert!(ok.can_receive && ok.can_send, "{ok:?}");
    assert_eq!(ok.message_count, Some(1));
    let bad = crate::setup::test_mail_with(
        cfg.imap.as_ref().unwrap(),
        cfg.smtp.as_ref(),
        "INBOX",
        &ResolvedSecret::Password("nope".into()),
        Some(Security::Plain),
    )
    .await;
    assert!(!bad.succeeded());
    assert!(bad.receive_error.unwrap().contains("login failed"));
}

#[tokio::test]
async fn polls_when_idle_is_refused() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 3, no_idle: true, ..Default::default() }));
    mailbox.lock().add(email("<p1@x.test>", &[], "A <a@example.test>", "Poll", "first"), false);
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 10);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&store) == 1).await;
    eventually("idle refused", || mailbox.lock().log.iter().any(|l| l == "IDLE")).await;
    mailbox.lock().add(email("<p2@x.test>", &[], "A <a@example.test>", "Poll 2", "second"), false);
    let conv = store.conversation_by_external("test-acct", "<p1@x.test>").unwrap().unwrap();
    h.connector.mark_read(&conv).await.unwrap();
    eventually("poll picked up new mail", || message_count(&store) == 2).await;
    assert!(mailbox.lock().log.iter().any(|l| l == "NOOP"));
    h.task.abort();
}

#[tokio::test]
async fn uidvalidity_change_on_empty_mailbox_resets_lastuid() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 2, next_uid: 40, ..Default::default() }));
    let push = Arc::new(Notify::new());
    let port = fake_imap(mailbox.clone(), push.clone()).await;
    let cfg = config(port, 1, 10);
    let store = Arc::new(Store::in_memory().unwrap());
    store.upsert_account(&cfg.account()).unwrap();
    store.set_sync_state("test-acct", CURSOR_UIDVALIDITY, "999").unwrap();
    store.set_sync_state("test-acct", CURSOR_LASTUID, "500").unwrap();
    let h = start(store.clone(), &cfg);
    eventually("idle", || mailbox.lock().log.iter().any(|l| l == "IDLE")).await;
    assert_eq!(store.sync_state("test-acct", CURSOR_LASTUID).unwrap().as_deref(), Some("40"));
    assert_eq!(store.sync_state("test-acct", CURSOR_UIDVALIDITY).unwrap().as_deref(), Some("2"));
    mailbox.lock().add(email("<new@x.test>", &[], "N <n@example.test>", "New", "after reset"), false);
    push.notify_waiters();
    eventually("new mail after reset", || message_count(&store) == 1).await;
    assert!(mailbox.lock().log.iter().any(|l| l == "UID SEARCH UID 41:*"));
    h.task.abort();
}

#[tokio::test]
async fn fresh_account_without_backfill_starts_at_uidnext() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 5, ..Default::default() }));
    for i in 0..3 {
        mailbox.lock().add(email(&format!("<o{i}@x.test>"), &[], "O <o@example.test>", "Old", "old"), false);
    }
    let push = Arc::new(Notify::new());
    let port = fake_imap(mailbox.clone(), push.clone()).await;
    let cfg = config(port, 1, 0);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("idle", || mailbox.lock().log.iter().any(|l| l == "IDLE")).await;
    assert_eq!(store.sync_state("test-acct", CURSOR_LASTUID).unwrap().as_deref(), Some("3"));
    assert_eq!(message_count(&store), 0);
    mailbox.lock().add(email("<n@x.test>", &[], "N <n@example.test>", "New", "new"), false);
    push.notify_waiters();
    eventually("only the new message", || message_count(&store) == 1).await;
    let log = mailbox.lock().log.clone();
    assert!(log.iter().any(|l| l == "UID SEARCH UID 4:*"), "{log:?}");
    assert!(!log.iter().any(|l| l.contains(" 1:*")), "{log:?}");
    h.task.abort();
}

#[tokio::test]
async fn failed_store_write_holds_the_cursor() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 9, ..Default::default() }));
    mailbox.lock().add(email("<a@x.test>", &[], "A <a@example.test>", "A", "a"), false);
    mailbox.lock().add(email("<b@x.test>", &[], "B <b@example.test>", "B", "b"), false);
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 10);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = Arc::new(Store::open(&path).unwrap());
    store.upsert_account(&cfg.account()).unwrap();
    store.set_sync_state("test-acct", CURSOR_UIDVALIDITY, "9").unwrap();
    store.set_sync_state("test-acct", CURSOR_LASTUID, "1").unwrap();
    store.set_sync_state("test-acct", CURSOR_HTML_BACKFILL, "1").unwrap();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch("CREATE TRIGGER fail_ingest BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'disk full'); END;")
        .unwrap();
    let h = start(store.clone(), &cfg);
    eventually("failed fetch", || mailbox.lock().log.iter().any(|l| l.starts_with("UID FETCH 2"))).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(store.sync_state("test-acct", CURSOR_LASTUID).unwrap().as_deref(), Some("1"));
    raw.execute_batch("DROP TRIGGER fail_ingest;").unwrap();
    eventually("retry delivers", || message_count(&store) == 1).await;
    eventually("cursor advances", || store.sync_state("test-acct", CURSOR_LASTUID).unwrap().as_deref() == Some("2")).await;
    h.task.abort();
}

fn long_thread(n: usize) -> Arc<Mutex<Mailbox>> {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 6, ..Default::default() }));
    let mut m = mailbox.lock();
    m.add(email("<t0@x.test>", &[], "Ada <ada@example.test>", "Thread", "start"), false);
    for i in 1..n {
        let id = format!("<t{i}@x.test>");
        m.add(email(&id, &["<t0@x.test>"], "Bob <bob@example.test>", "Re: Thread", "more"), i % 3 == 0);
    }
    drop(m);
    mailbox
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn marking_a_long_thread_read_is_one_store() {
    let mailbox = long_thread(40);
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 100);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&store) == 40).await;
    eventually("idle", || mailbox.lock().log.iter().any(|l| l == "IDLE")).await;
    let before = mailbox.lock().log.len();
    let conv = store.conversation_by_external("test-acct", "<t0@x.test>").unwrap().unwrap();
    h.connector.mark_read(&conv).await.unwrap();
    eventually("all seen", || mailbox.lock().msgs.iter().all(|m| m.flags.contains(&"\\Seen".to_string()))).await;
    let log: Vec<String> = mailbox.lock().log[before..].to_vec();
    assert!(!log.iter().any(|l| l.contains("HEADER MESSAGE-ID")), "{log:?}");
    let stores: Vec<&String> = log.iter().filter(|l| l.starts_with("UID STORE")).collect();
    assert_eq!(stores, ["UID STORE 1:40 +FLAGS.SILENT (\\Seen)"]);
    h.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn marking_read_after_a_restart_still_finds_the_uids() {
    let mailbox = long_thread(5);
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 100);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&store) == 5).await;
    h.task.abort();
    mailbox.lock().add(email("<t9@x.test>", &["<t0@x.test>"], "Bob <bob@example.test>", "Re: Thread", "late"), false);
    let h2 = start(store.clone(), &cfg);
    eventually("resume", || message_count(&store) == 6).await;
    eventually("idle", || mailbox.lock().log.iter().filter(|l| *l == "IDLE").count() >= 2).await;
    let conv = store.conversation_by_external("test-acct", "<t0@x.test>").unwrap().unwrap();
    h2.connector.mark_read(&conv).await.unwrap();
    eventually("all seen", || mailbox.lock().msgs.iter().all(|m| m.flags.contains(&"\\Seen".to_string()))).await;
    h2.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn bench_mark_read_commands() {
    let mailbox = long_thread(200);
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 200);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&store) == 200).await;
    eventually("idle", || mailbox.lock().log.iter().any(|l| l == "IDLE")).await;
    let (before, bytes) = { let m = mailbox.lock(); (m.log.len(), m.sent_bytes) };
    let conv = store.conversation_by_external("test-acct", "<t0@x.test>").unwrap().unwrap();
    let t = std::time::Instant::now();
    h.connector.mark_read(&conv).await.unwrap();
    eventually("all seen", || mailbox.lock().msgs.iter().all(|m| m.flags.contains(&"\\Seen".to_string()))).await;
    let took = t.elapsed();
    let m = mailbox.lock();
    let log = &m.log[before..];
    eprintln!(
        "mark_read 200-message thread: {} commands ({} SEARCH, {} STORE), {} bytes from server, {:.1} ms",
        log.iter().filter(|l| *l != "IDLE" && *l != "DONE").count(),
        log.iter().filter(|l| l.starts_with("UID SEARCH")).count(),
        log.iter().filter(|l| l.starts_with("UID STORE")).count(),
        m.sent_bytes - bytes,
        took.as_secs_f64() * 1000.0
    );
    drop(m);
    h.task.abort();
}

fn reply_target(store: &Store) -> birdsong_core::Conversation {
    store.conversation_by_external("test-acct", "<root@x.test>").unwrap().expect("thread")
}

async fn synced_thread() -> (Arc<Mutex<Mailbox>>, Arc<Mutex<SmtpLog>>, AccountConfig, Arc<Store>, Harness) {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 4, ..Default::default() }));
    mailbox.lock().add(email("<root@x.test>", &[], "Ada <ada@example.test>", "Lunch", "Lunch?"), false);
    let imap_port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let smtp_log = Arc::new(Mutex::new(SmtpLog::default()));
    let smtp_port = fake_smtp(smtp_log.clone()).await;
    let cfg = config(imap_port, smtp_port, 10);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&store) == 1).await;
    eventually("idle", || mailbox.lock().log.iter().any(|l| l == "IDLE")).await;
    (mailbox, smtp_log, cfg, store, h)
}

#[tokio::test]
async fn sent_mail_is_appended_to_the_special_use_sent_mailbox() {
    let (mailbox, smtp_log, _cfg, store, h) = synced_thread().await;
    mailbox.lock().list = vec![
        "* LIST (\\HasNoChildren) \"/\" \"INBOX\"".into(),
        "* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent Items\"".into(),
    ];
    h.connector.send(&reply_target(&store), "On my way", None).await.unwrap();
    let m = mailbox.lock();
    assert_eq!(m.appended.len(), 1, "{:?}", m.log);
    let (name, flags, data) = &m.appended[0];
    assert_eq!(name, "Sent Items");
    assert_eq!(flags, "\\Seen");
    let text = String::from_utf8_lossy(data);
    assert!(text.contains("Subject: Re: Lunch\r\n"), "{text}");
    assert!(text.ends_with("On my way"), "{text}");
    // The copy is the very message that went over SMTP.
    let id = text.lines().find(|l| l.starts_with("Message-ID:")).unwrap();
    assert!(smtp_log.lock().data.contains(id));
    h.task.abort();
}

#[tokio::test]
async fn sent_copy_falls_back_to_a_mailbox_named_sent() {
    let (mailbox, _smtp, _cfg, store, h) = synced_thread().await;
    h.connector.send(&reply_target(&store), "Hi", None).await.unwrap();
    assert_eq!(mailbox.lock().appended.first().map(|a| a.0.clone()).as_deref(), Some("Sent"));
    h.task.abort();
}

#[tokio::test]
async fn a_refused_sent_copy_does_not_fail_the_send() {
    let (mailbox, smtp_log, _cfg, store, h) = synced_thread().await;
    mailbox.lock().refuse_append = true;
    h.connector.send(&reply_target(&store), "Still goes out", None).await.unwrap();
    assert!(mailbox.lock().appended.is_empty());
    assert!(smtp_log.lock().data.contains("Still goes out"));
    let (_, msgs) = store.conversation(&reply_target(&store).id).unwrap().unwrap();
    assert!(msgs.iter().any(|m| m.outbound && m.body == "Still goes out"));
    h.task.abort();
}

fn unread(store: &Store, ext: &str) -> Option<i64> {
    store.conversation_by_external("test-acct", ext).unwrap().map(|c| c.unread_count)
}

#[tokio::test]
async fn remote_reads_and_deletions_are_pulled_on_reconnect() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 4, ..Default::default() }));
    {
        let mut m = mailbox.lock();
        m.add(email("<a@x.test>", &[], "A <a@example.test>", "A", "a"), false);
        m.add(email("<b@x.test>", &[], "B <b@example.test>", "B", "b"), false);
        m.add(email("<c@x.test>", &[], "C <c@example.test>", "C", "c"), false);
    }
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 10);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&store) == 3).await;
    h.task.abort();
    assert_eq!(unread(&store, "<a@x.test>"), Some(1));

    // Meanwhile, on another device: read A, delete B.
    {
        let mut m = mailbox.lock();
        m.msgs[0].flags.push("\\Seen".into());
        m.msgs.remove(1);
    }
    let h2 = start(store.clone(), &cfg);
    eventually("remote read applied", || unread(&store, "<a@x.test>") == Some(0)).await;
    eventually("remote delete applied", || unread(&store, "<b@x.test>").is_none()).await;
    assert_eq!(unread(&store, "<c@x.test>"), Some(1), "untouched mail stays");
    h2.task.abort();
}

#[tokio::test]
async fn uidvalidity_change_resyncs_flags_and_drops_vanished_mail() {
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 1, ..Default::default() }));
    {
        let mut m = mailbox.lock();
        m.add(email("<a@x.test>", &[], "A <a@example.test>", "A", "a"), false);
        m.add(email("<b@x.test>", &[], "B <b@example.test>", "B", "b"), false);
    }
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 10);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&store) == 2).await;
    h.task.abort();

    // The server renumbered everything: new validity, B is gone, A is now read.
    {
        let mut m = mailbox.lock();
        m.validity = 2;
        m.msgs.clear();
        m.next_uid = 100;
        let uid = m.add(email("<a@x.test>", &[], "A <a@example.test>", "A", "a"), true);
        assert_eq!(uid, 101);
    }
    let h2 = start(store.clone(), &cfg);
    eventually("flags resynced", || unread(&store, "<a@x.test>") == Some(0)).await;
    eventually("vanished mail dropped", || unread(&store, "<b@x.test>").is_none()).await;
    assert_eq!(store.sync_state("test-acct", CURSOR_UIDVALIDITY).unwrap().as_deref(), Some("2"));
    h2.task.abort();
}

fn base64_lines(data: &[u8]) -> String {
    let b = base64::engine::general_purpose::STANDARD.encode(data);
    b.as_bytes().chunks(76).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("\r\n")
}

fn with_parts(id: &str, subject: &str, ctype: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Ada <ada@example.test>\r\nTo: me@example.test\r\nSubject: {subject}\r\nDate: Tue, 3 Nov 2026 10:00:00 +0000\r\nMessage-ID: {id}\r\nMIME-Version: 1.0\r\nContent-Type: {ctype}\r\n\r\n{body}"
    )
    .into_bytes()
}

/// Mail with attachments of every common shape, plus plain mail that must be fetched whole.
fn attachment_mailbox() -> Arc<Mutex<Mailbox>> {
    let blob = |n: usize| (0..n).map(|i| (i * 7 % 251) as u8).collect::<Vec<u8>>();
    let pdf = base64_lines(&blob(200_001));
    let png = base64_lines(&blob(60_000));
    let tiny = base64_lines(&blob(300));
    let zip = base64_lines(&blob(120_000));
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 9, ..Default::default() }));
    let mut m = mailbox.lock();
    m.add(
        with_parts(
            "<pdf@x.test>",
            "Contract",
            "multipart/mixed; boundary=\"outer\"",
            &format!(
                "This is a multi-part message in MIME format.\r\n--outer\r\nContent-Type: multipart/alternative; boundary=\"inner\"\r\n\r\n--inner\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nSigned copy attached =E2=9C=93\r\n--inner\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Signed copy <b>attached</b></p>\r\n--inner--\r\n--outer\r\nContent-Type: application/pdf; name=\"=?utf-8?q?R=C3=A9sum=C3=A9.pdf?=\"\r\nContent-Disposition: attachment; filename=\"=?utf-8?q?R=C3=A9sum=C3=A9.pdf?=\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{pdf}\r\n--outer--\r\n"
            ),
        ),
        false,
    );
    m.add(
        with_parts(
            "<png@x.test>",
            "Photo",
            "multipart/related; boundary=rel",
            &format!(
                "--rel\r\nContent-Type: text/html; charset=iso-8859-1\r\n\r\n<div>Caf\u{e9} <img src=\"cid:p\"></div>\r\n--rel\r\nContent-Type: image/png; name=\"p.png\"\r\nContent-ID: <p>\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\n{png}\r\n--rel--\r\n"
            ),
        ),
        true,
    );
    m.add(
        with_parts(
            "<tiny@x.test>",
            "Small",
            "multipart/mixed; boundary=b",
            &format!(
                "--b\r\nContent-Type: text/plain\r\n\r\nsmall one\r\n--b\r\nContent-Type: image/gif; name=\"dot.gif\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{tiny}\r\n--b--\r\n"
            ),
        ),
        false,
    );
    m.add(email("<plain@x.test>", &[], "Bob <bob@example.test>", "Plain", "just text"), false);
    m.add(
        with_parts(
            "<zip@x.test>",
            "Invite and files",
            "multipart/mixed; boundary=z",
            &format!(
                "--z\r\nContent-Type: text/html\r\n\r\n<p>See the invite</p>\r\n--z\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST; name=invite.ics\r\nContent-Disposition: attachment; filename=invite.ics\r\n\r\nBEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n--z\r\nContent-Type: application/zip; name=files.zip\r\nContent-Transfer-Encoding: base64\r\n\r\n{zip}\r\n--z\r\nContent-Type: text/plain\r\n\r\nfooter text\r\n--z--\r\n"
            ),
        ),
        false,
    );
    drop(m);
    mailbox
}

async fn fetch_all(mailbox: &Arc<Mutex<Mailbox>>, lean: bool) -> (Vec<birdsong_core::IncomingMessage>, usize, Vec<String>) {
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let mut c = ImapClient::connect("127.0.0.1", port, Security::Plain).await.unwrap();
    c.login("me@example.test", "pw").await.unwrap();
    c.select("INBOX").await.unwrap();
    let (bytes, log) = { let m = mailbox.lock(); (m.sent_bytes, m.log.len()) };
    let fetched = if lean { c.fetch_lean("1:*", false).await.unwrap() } else { c.fetch("1:*", false).await.unwrap() };
    let (bytes, log) = { let m = mailbox.lock(); (m.sent_bytes - bytes, m.log[log..].to_vec()) };
    c.logout().await;
    let account = config(port, 1, 10).account();
    (fetched.iter().map(|f| crate::connector::convert(f, &account, "9")).collect(), bytes, log)
}

#[tokio::test]
async fn lean_fetch_matches_whole_messages_without_the_attachment_bytes() {
    let mailbox = attachment_mailbox();
    let (whole, whole_bytes, whole_log) = fetch_all(&mailbox, false).await;
    let (lean, lean_bytes, lean_log) = fetch_all(&mailbox, true).await;
    eprintln!(
        "5 messages: whole {whole_bytes} bytes in {} commands, lean {lean_bytes} bytes in {} commands",
        whole_log.len(),
        lean_log.len()
    );
    assert_eq!(whole.len(), 5);
    assert_eq!(lean.len(), 5);
    for (w, l) in whole.iter().zip(&lean) {
        assert_eq!(w.external_id, l.external_id);
        assert_eq!(w.body, l.body, "{}", w.external_id);
        assert_eq!(w.html, l.html, "{}", w.external_id);
        assert_eq!((w.subject.as_deref(), w.read, w.sent_at), (l.subject.as_deref(), l.read, l.sent_at));
        assert_eq!(w.attachments.len(), l.attachments.len(), "{}", w.external_id);
        for (a, b) in w.attachments.iter().zip(&l.attachments) {
            assert_eq!((&a.filename, &a.mime_type), (&b.filename, &b.mime_type));
            assert!(a.size.abs_diff(b.size) <= 2, "{} {} vs {}", a.filename, a.size, b.size);
        }
    }
    let pdf = &lean[0];
    assert_eq!(pdf.body, "Signed copy attached ✓");
    assert_eq!(pdf.attachments[0].filename, "Résumé.pdf");
    assert_eq!(pdf.attachments[0].size, 200_001);
    assert_eq!(lean[4].attachments.iter().map(|a| a.filename.as_str()).collect::<Vec<_>>(), ["invite.ics", "files.zip"]);
    // The three big messages leave their attachments behind; the tiny and plain ones are fetched whole.
    assert!(lean_bytes * 5 < whole_bytes, "{lean_bytes} vs {whole_bytes}");
    assert!(lean_log.iter().any(|l| l.contains("BODY.PEEK[]") && l.starts_with("UID FETCH 3:4 ")), "{lean_log:?}");
    assert_eq!(lean_log.len(), 5, "{lean_log:?}");

    // Plain mail pays one small BODYSTRUCTURE round trip per chunk and nothing else.
    let plain = long_thread(50);
    let (whole, whole_bytes, _) = fetch_all(&plain, false).await;
    let (lean, lean_bytes, lean_log) = fetch_all(&plain, true).await;
    eprintln!("50 plain messages: whole {whole_bytes} bytes, lean {lean_bytes} bytes in {} commands", lean_log.len());
    assert_eq!(whole.iter().map(|m| &m.body).collect::<Vec<_>>(), lean.iter().map(|m| &m.body).collect::<Vec<_>>());
    assert_eq!(lean_log.len(), 2);
}

#[tokio::test]
async fn lean_fetch_falls_back_when_bodystructure_is_refused() {
    let mailbox = attachment_mailbox();
    mailbox.lock().no_bodystructure = true;
    let (lean, _, log) = fetch_all(&mailbox, true).await;
    assert_eq!(lean.len(), 5);
    assert_eq!(lean[0].attachments[0].size, 200_001);
    assert!(log.iter().any(|l| l == "FETCH 1:* (UID FLAGS BODY.PEEK[])"), "{log:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connector_syncs_attachment_mail_lean() {
    let mailbox = attachment_mailbox();
    let port = fake_imap(mailbox.clone(), Arc::new(Notify::new())).await;
    let cfg = config(port, 1, 100);
    let store = Arc::new(Store::in_memory().unwrap());
    let h = start(store.clone(), &cfg);
    eventually("backfill", || message_count(&store) == 5).await;
    let conv = store.conversation_by_external("test-acct", "<pdf@x.test>").unwrap().unwrap();
    let (_, msgs) = store.conversation(&conv.id).unwrap().unwrap();
    assert_eq!(msgs[0].body, "Signed copy attached ✓");
    assert_eq!(msgs[0].html.as_deref(), Some("<p>Signed copy <b>attached</b></p>"));
    assert_eq!(msgs[0].attachments[0].filename, "Résumé.pdf");
    assert!(mailbox.lock().log.iter().any(|l| l.contains("BODYSTRUCTURE")));
    h.task.abort();
}

/// Runs one message through BODYSTRUCTURE, plan and rebuild, with `tweak` applied to
/// the fetched sections first.
fn lean_rebuild(raw: &[u8], tweak: impl FnOnce(&mut std::collections::HashMap<String, crate::lean::Value>)) -> Option<Vec<u8>> {
    let (bs, sections) = structure(raw);
    let line = crate::imap::ImapLine { text: format!("* 1 FETCH (UID 1 BODYSTRUCTURE {bs})"), ..Default::default() };
    let part = crate::lean::parse_structure(&crate::lean::parse_fetch_line(line).unwrap().items["BODYSTRUCTURE"]).unwrap();
    let plan = crate::lean::plan(&part).unwrap();
    let mut got: std::collections::HashMap<String, crate::lean::Value> = plan
        .items
        .iter()
        .map(|item| {
            let name = item.trim_start_matches("BODY.PEEK[").trim_end_matches(']');
            (format!("BODY[{name}]"), crate::lean::Value::Str(sections[name].clone()))
        })
        .collect();
    tweak(&mut got);
    crate::lean::rebuild(&part, &mut got)
}

fn pdf_mail() -> Vec<u8> {
    attachment_mailbox().lock().msgs[0].raw.clone()
}

#[test]
fn rebuild_rejects_missing_or_empty_sections() {
    assert!(lean_rebuild(&pdf_mail(), |_| {}).is_some());
    for name in ["BODY[1.MIME]", "BODY[1.1.MIME]", "BODY[2.MIME]", "BODY[HEADER]"] {
        assert!(lean_rebuild(&pdf_mail(), |g| { g.insert(name.into(), crate::lean::Value::Nil); }).is_none(), "{name} NIL");
        assert!(lean_rebuild(&pdf_mail(), |g| { g.insert(name.into(), crate::lean::Value::Str(vec![])); }).is_none(), "{name} empty");
    }
    // A text body BODYSTRUCTURE says is non-empty must not come back empty.
    assert!(lean_rebuild(&pdf_mail(), |g| { g.insert("BODY[1.1]".into(), crate::lean::Value::Nil); }).is_none());
    assert!(lean_rebuild(&pdf_mail(), |g| { g.remove("BODY[1.2]"); }).is_none());
}

#[test]
fn rebuild_rejects_a_boundary_the_headers_disagree_with() {
    // BODYSTRUCTURE reports one boundary, the part's own header declares another.
    let raw = String::from_utf8(pdf_mail()).unwrap();
    let (bs, _) = structure(raw.as_bytes());
    let lying = bs.replace("\"inner\"", "\"other\"");
    let line = crate::imap::ImapLine { text: format!("* 1 FETCH (UID 1 BODYSTRUCTURE {lying})"), ..Default::default() };
    let part = crate::lean::parse_structure(&crate::lean::parse_fetch_line(line).unwrap().items["BODYSTRUCTURE"]).unwrap();
    let (_, sections) = structure(raw.as_bytes());
    let mut got: std::collections::HashMap<String, crate::lean::Value> = crate::lean::plan(&part)
        .unwrap()
        .items
        .iter()
        .map(|item| {
            let name = item.trim_start_matches("BODY.PEEK[").trim_end_matches(']');
            (format!("BODY[{name}]"), crate::lean::Value::Str(sections[name].clone()))
        })
        .collect();
    assert!(crate::lean::rebuild(&part, &mut got).is_none());
}

#[tokio::test]
async fn lean_fetch_falls_back_to_whole_when_a_section_comes_back_nil() {
    let mailbox = attachment_mailbox();
    mailbox.lock().nil_sections = vec!["1.MIME".into()];
    let (whole, _, _) = fetch_all(&attachment_mailbox(), false).await;
    let (lean, _, log) = fetch_all(&mailbox, true).await;
    assert_eq!(lean.len(), 5);
    for (w, l) in whole.iter().zip(&lean) {
        assert_eq!((&w.body, &w.html), (&l.body, &l.html), "{}", w.external_id);
    }
    // Every lean candidate here has a part 1, so all three go back to a whole fetch.
    assert!(log.iter().any(|l| l == "UID FETCH 1:5 (UID FLAGS BODY.PEEK[])"), "{log:?}");
    assert_eq!(lean[0].attachments[0].size, 200_001);
}

#[tokio::test]
async fn lean_fetch_ignores_unsolicited_fetch_responses() {
    let mailbox = attachment_mailbox();
    mailbox.lock().unsolicited = true;
    let (lean, _, log) = fetch_all(&mailbox, true).await;
    assert_eq!(lean.iter().map(|m| m.external_id.as_str()).collect::<Vec<_>>().len(), 5);
    assert!(!log.iter().any(|l| l.contains(" 37 ") || l.contains("37:") || l.contains(",37")), "{log:?}");
    // Messages that were described still split into lean and whole as usual.
    assert!(log.iter().any(|l| l.starts_with("UID FETCH 3:4 ") && l.contains("BODY.PEEK[]")), "{log:?}");
    assert_eq!(log.len(), 5, "{log:?}");
}

#[tokio::test]
async fn a_sender_cannot_set_the_lean_attachment_size() {
    let pdf = base64_lines(&(0..90_000u32).map(|i| (i % 251) as u8).collect::<Vec<u8>>());
    let raw = with_parts(
        "<spoof@x.test>",
        "Spoof",
        "multipart/mixed; boundary=s",
        &format!(
            "--s\r\nContent-Type: text/plain\r\n\r\nhello\r\n--s\r\nContent-Type: text/plain; name=notes.txt\r\nX-Birdsong-Size: 1\r\n\r\nshort notes\r\n--s\r\nContent-Type: application/pdf; name=a.pdf\r\nX-Birdsong-Size: 5\r\nContent-Transfer-Encoding: base64\r\n\r\n{pdf}\r\n--s--\r\n"
        ),
    );
    let mailbox = Arc::new(Mutex::new(Mailbox { validity: 9, ..Default::default() }));
    mailbox.lock().add(raw, false);
    let (whole, _, _) = fetch_all(&mailbox, false).await;
    let (lean, _, log) = fetch_all(&mailbox, true).await;
    assert!(log.iter().any(|l| l.contains("BODY.PEEK[3.MIME]")), "fetched lean: {log:?}");
    let sizes = |m: &birdsong_core::IncomingMessage| m.attachments.iter().map(|a| a.size).collect::<Vec<_>>();
    assert_eq!(sizes(&whole[0]), [11, 90_000]);
    assert_eq!(sizes(&lean[0]), [11, 90_000]);
}
