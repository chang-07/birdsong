use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use async_trait::async_trait;
use birdsong_core::{Account, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Store};
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags};

use crate::mime;

const POLL: Duration = Duration::from_secs(15);
const INITIAL_DAYS: i64 = 45;
const INITIAL_LIMIT: i64 = 2000;
const BATCH: i64 = 500;
const CURSOR: &str = "applemail.rowid";
const INBOXES: [&str; 1] = ["inbox"];
const SENT: [&str; 4] = ["sent", "sent items", "sent messages", "sent mail"];
const REINDEX_EVERY: Duration = Duration::from_secs(60);
const HOLD_MISSING: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub rowid: i64,
    pub conversation: i64,
    pub mailbox: i64,
    pub sender: String,
    pub sender_name: String,
    pub subject: String,
    pub summary: String,
    pub received: i64,
    pub read: bool,
    pub message_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    Inbox,
    Sent,
}

pub fn folder_for(url: &str) -> Option<Folder> {
    let leaf = url.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    let leaf = url::form_urlencoded::parse(format!("x={leaf}").as_bytes()).next().map(|(_, v)| v.to_lowercase()).unwrap_or_default();
    let leaf = leaf.trim_end_matches(".mbox");
    if INBOXES.contains(&leaf) {
        Some(Folder::Inbox)
    } else if SENT.contains(&leaf) {
        Some(Folder::Sent)
    } else {
        None
    }
}

pub fn default_root() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join("Library/Mail/V10")
}

pub fn thread_key(conversation: i64, message_id: Option<&str>, rowid: i64) -> String {
    match (conversation, message_id) {
        (c, _) if c != 0 => format!("applemail:{c}"),
        (_, Some(m)) => m.to_string(),
        _ => format!("applemail-row:{rowid}"),
    }
}

pub fn strip_id(id: &str) -> String {
    id.trim().trim_start_matches('<').trim_end_matches('>').to_string()
}

pub fn emlx_payload(data: &[u8]) -> Option<&[u8]> {
    let newline = data.iter().position(|b| *b == b'\n')?;
    let len: usize = std::str::from_utf8(data.get(..newline)?).ok()?.trim().parse().ok()?;
    let start = newline + 1;
    data.get(start..start.checked_add(len)?.min(data.len()))
}

pub type Found = (Row, Folder, Option<Vec<u8>>);

fn select(db: &Connection, tail: &str, params: &[&dyn rusqlite::ToSql]) -> anyhow::Result<Vec<Row>> {
    let sql = format!(
        "SELECT m.ROWID, m.conversation_id, m.mailbox, COALESCE(a.address, ''), COALESCE(a.comment, ''),
                COALESCE(m.subject_prefix, '') || COALESCE(s.subject, ''), COALESCE(su.summary, ''),
                COALESCE(m.date_received, m.date_sent, 0), m.read, g.message_id_header
         FROM messages m
         LEFT JOIN addresses a ON a.ROWID = m.sender
         LEFT JOIN subjects s ON s.ROWID = m.subject
         LEFT JOIN summaries su ON su.ROWID = m.summary
         LEFT JOIN message_global_data g ON g.ROWID = m.global_message_id
         WHERE m.deleted = 0 AND {tail}"
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params, |r| {
        Ok(Row {
            rowid: r.get(0)?,
            conversation: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
            mailbox: r.get(2)?,
            sender: r.get(3)?,
            sender_name: r.get(4)?,
            subject: r.get(5)?,
            summary: r.get(6)?,
            received: r.get(7)?,
            read: r.get::<_, i64>(8)? != 0,
            message_id: r.get::<_, Option<String>>(9)?.map(|m| strip_id(&m)).filter(|m| !m.is_empty()),
        })
    })?;
    Ok(rows.filter_map(Result::ok).collect())
}

pub struct Reader {
    root: PathBuf,
    files: Mutex<HashMap<i64, PathBuf>>,
    last_reindex: Mutex<Option<Instant>>,
}

#[derive(Debug, Default)]
pub struct SyncState {
    pub unread_seen: HashMap<i64, i64>,
    pub missing_since: HashMap<i64, Instant>,
}

impl Reader {
    pub fn new(root: PathBuf) -> Self {
        Self { root, files: Mutex::new(HashMap::new()), last_reindex: Mutex::new(None) }
    }

    pub fn index_path(&self) -> PathBuf {
        self.root.join("MailData/Envelope Index")
    }

    pub fn open(&self) -> anyhow::Result<Connection> {
        let path = self.index_path();
        if !path.exists() {
            bail!("Apple Mail has no mail on this Mac yet (no {})", path.display());
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(&path, flags)
            .map_err(|e| anyhow!("cannot read Apple Mail's index ({e}); grant Birdsong Full Disk Access"))?;
        db.busy_timeout(Duration::from_secs(3))?;
        Ok(db)
    }

    pub fn folders(&self, db: &Connection) -> anyhow::Result<HashMap<i64, Folder>> {
        let mut stmt = db.prepare("SELECT ROWID, url FROM mailboxes")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows.filter_map(Result::ok).filter_map(|(id, url)| folder_for(&url).map(|f| (id, f))).collect())
    }

    pub fn rows(&self, db: &Connection, folders: &HashMap<i64, Folder>, after: Option<i64>, since: i64) -> anyhow::Result<Vec<Row>> {
        if folders.is_empty() {
            return Ok(vec![]);
        }
        let ids = folders.keys().map(i64::to_string).collect::<Vec<_>>().join(",");
        let (cond, order, limit) = match after {
            Some(a) => (format!("m.ROWID > {a}"), "ASC", BATCH),
            None => (format!("m.date_received >= {since}"), "DESC", INITIAL_LIMIT),
        };
        let mut out = select(db, &format!("m.mailbox IN ({ids}) AND {cond} ORDER BY m.ROWID {order} LIMIT {limit}"), &[])?;
        out.sort_by_key(|r| r.rowid);
        Ok(out)
    }

    pub fn inbox_recent(&self, limit: i64, unread_only: bool) -> anyhow::Result<Vec<Row>> {
        let db = self.open()?;
        let folders = self.folders(&db)?;
        let ids: Vec<String> = folders.iter().filter(|(_, f)| **f == Folder::Inbox).map(|(id, _)| id.to_string()).collect();
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let unread = if unread_only { "AND m.read = 0" } else { "" };
        select(&db, &format!("m.mailbox IN ({}) {unread} ORDER BY m.date_received DESC LIMIT {}", ids.join(","), limit.max(1)), &[])
    }

    pub fn find(&self, message_id: &str) -> anyhow::Result<Option<Found>> {
        let db = self.open()?;
        let folders = self.folders(&db)?;
        let wanted = strip_id(message_id);
        let hits = select(&db, "g.message_id_header IN (?1, ?2) ORDER BY m.ROWID DESC LIMIT 5", &[&wanted, &format!("<{wanted}>")])?;
        let Some(row) = hits.into_iter().next() else { return Ok(None) };
        let folder = folders.get(&row.mailbox).copied().unwrap_or(Folder::Inbox);
        let source = self.source(row.rowid);
        Ok(Some((row, folder, source)))
    }

    pub fn recipients(&self, db: &Connection, rowids: &[i64]) -> anyhow::Result<HashMap<i64, Vec<String>>> {
        let mut out: HashMap<i64, Vec<String>> = HashMap::new();
        for chunk in rowids.chunks(400) {
            let ids = chunk.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT r.message, a.address FROM recipients r JOIN addresses a ON a.ROWID = r.address WHERE r.message IN ({ids})"
            );
            let mut stmt = db.prepare(&sql)?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for (id, addr) in rows.filter_map(Result::ok) {
                out.entry(id).or_default().push(addr.to_lowercase());
            }
        }
        Ok(out)
    }

    pub fn unread_by_conversation(&self, db: &Connection, folders: &HashMap<i64, Folder>, since: i64) -> anyhow::Result<HashMap<i64, i64>> {
        let inbox: Vec<String> = folders.iter().filter(|(_, f)| **f == Folder::Inbox).map(|(id, _)| id.to_string()).collect();
        if inbox.is_empty() {
            return Ok(HashMap::new());
        }
        let sql = format!(
            "SELECT conversation_id, SUM(read = 0) FROM messages
             WHERE deleted = 0 AND mailbox IN ({}) AND date_received >= {since} AND conversation_id != 0
             GROUP BY conversation_id",
            inbox.join(",")
        );
        let mut stmt = db.prepare(&sql)?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    fn reindex(&self) {
        {
            let mut last = self.last_reindex.lock();
            if last.is_some_and(|at| at.elapsed() < REINDEX_EVERY) {
                return;
            }
            *last = Some(Instant::now());
        }
        let mut files = HashMap::new();
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for e in entries.flatten() {
                let path = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if path.is_dir() {
                    if name != "MailData" {
                        stack.push(path);
                    }
                } else if let Some(stem) = name.strip_suffix(".emlx") {
                    let partial = stem.ends_with(".partial");
                    if let Ok(id) = stem.trim_end_matches(".partial").parse::<i64>()
                        && (!partial || !files.contains_key(&id))
                    {
                        files.insert(id, path);
                    }
                }
            }
        }
        *self.files.lock() = files;
    }

    pub fn source(&self, rowid: i64) -> Option<Vec<u8>> {
        let mut path = self.files.lock().get(&rowid).cloned();
        if path.is_none() {
            self.reindex();
            path = self.files.lock().get(&rowid).cloned();
        }
        let data = std::fs::read(path?).ok()?;
        emlx_payload(&data).map(<[u8]>::to_vec)
    }
}

pub fn to_incoming(row: &Row, folder: Folder, source: Option<&[u8]>, recipients: &[String]) -> IncomingMessage {
    let parsed = source.map(mime::parse);
    let message_id = row.message_id.clone().or_else(|| parsed.as_ref().and_then(|p| p.message_id()));
    let sender = row.sender.to_lowercase();
    let mut participants: BTreeSet<String> = recipients.iter().cloned().collect();
    if !sender.is_empty() {
        participants.insert(sender.clone());
    }
    let normalized = mime::normalize_subject(&row.subject);
    let text = parsed.as_ref().map(|p| p.text.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| row.summary.clone());
    IncomingMessage {
        external_id: message_id.clone().unwrap_or_else(|| format!("applemail-row:{}", row.rowid)),
        thread_key: thread_key(row.conversation, message_id.as_deref(), row.rowid),
        thread_title: if normalized.is_empty() { "(no subject)".into() } else { normalized },
        participants: participants.into_iter().collect(),
        sender_name: if row.sender_name.trim().is_empty() { row.sender.clone() } else { row.sender_name.clone() },
        sender_handle: if sender.is_empty() { "unknown".into() } else { sender },
        sent_at: parsed.as_ref().and_then(|p| p.date_millis).unwrap_or(row.received.saturating_mul(1000)),
        subject: (!row.subject.is_empty()).then(|| row.subject.clone()),
        body: text,
        outbound: folder == Folder::Sent,
        read: row.read || folder == Folder::Sent,
        attachments: parsed.as_ref().map(|p| p.attachments.clone()).unwrap_or_default(),
        html: parsed.and_then(|p| p.html),
    }
}

pub struct AppleMailConnector {
    account: Account,
    reader: Arc<Reader>,
    ctx: Mutex<Option<Context>>,
}

impl AppleMailConnector {
    pub fn new(account: Account) -> Self {
        Self::with_root(account, default_root())
    }

    pub fn with_root(account: Account, root: PathBuf) -> Self {
        Self { account, reader: Arc::new(Reader::new(root)), ctx: Mutex::new(None) }
    }

    pub fn sync_once(reader: &Reader, ctx: &Context, state: &mut SyncState) -> anyhow::Result<usize> {
        let db = reader.open()?;
        let folders = reader.folders(&db)?;
        let since = chrono::Utc::now().timestamp() - INITIAL_DAYS * 86_400;
        let after = ctx.cursor(CURSOR).and_then(|c| c.parse::<i64>().ok());
        let rows = reader.rows(&db, &folders, after, since)?;
        let rowids: Vec<i64> = rows.iter().map(|r| r.rowid).collect();
        let recipients = reader.recipients(&db, &rowids)?;
        let mut batch: Vec<IncomingMessage> = Vec::with_capacity(rows.len());
        let mut cursor = after;
        for r in &rows {
            let Some(folder) = folders.get(&r.mailbox).copied() else { continue };
            let source = reader.source(r.rowid);
            if source.is_none() && after.is_some() {
                let first = *state.missing_since.entry(r.rowid).or_insert_with(Instant::now);
                if first.elapsed() < HOLD_MISSING {
                    break;
                }
            }
            state.missing_since.remove(&r.rowid);
            batch.push(to_incoming(r, folder, source.as_deref(), recipients.get(&r.rowid).map(Vec::as_slice).unwrap_or(&[])));
            cursor = Some(r.rowid);
        }
        let delivered = ctx.try_deliver_batch(&batch)?;
        if let Some(max) = cursor.or(after.is_none().then_some(0)) {
            ctx.set_cursor(CURSOR, &max.to_string());
            state.missing_since.retain(|id, _| *id > max);
        }
        let mut changed = false;
        for (conv, unread) in reader.unread_by_conversation(&db, &folders, since)? {
            if state.unread_seen.insert(conv, unread) != Some(unread) && unread == 0 {
                let id = Store::identifier(&[&ctx.account_id, &thread_key(conv, None, 0)]);
                if ctx.store.mark_read(&id, true).is_ok() {
                    changed = true;
                }
            }
        }
        if changed {
            ctx.poke();
        }
        Ok(delivered)
    }

    fn context(&self) -> anyhow::Result<Context> {
        self.ctx.lock().clone().ok_or_else(|| anyhow!("Apple Mail is not connected yet"))
    }
}

#[async_trait]
impl Connector for AppleMailConnector {
    fn account(&self) -> &Account {
        &self.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        *self.ctx.lock() = Some(ctx.clone());
        ctx.status(ConnectorState::Connecting, None);
        let mut seen = SyncState::default();
        loop {
            let reader = self.reader.clone();
            let c = ctx.clone();
            let mut s = std::mem::take(&mut seen);
            let result = tokio::task::spawn_blocking(move || {
                let r = Self::sync_once(&reader, &c, &mut s);
                (r, s)
            })
            .await;
            match result {
                Ok((Ok(_), s)) => {
                    seen = s;
                    ctx.status(ConnectorState::Live, None);
                }
                Ok((Err(e), s)) => {
                    seen = s;
                    tracing::warn!("apple mail: {e:#}");
                    ctx.status(ConnectorState::Error, Some(format!("{e:#}")));
                }
                Err(e) => ctx.status(ConnectorState::Error, Some(e.to_string())),
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        if !script::mail_running() {
            bail!("Mail is not running; open it, then send again");
        }
        if let Some(env) = envelope {
            if let Some(parent) = env.in_reply_to.as_deref() {
                return script::reply(&strip_id(parent), body).await;
            }
            return script::compose(&env.to, &env.cc, &env.subject, body).await;
        }
        let ctx = self.context()?;
        let id = conversation.id.clone();
        let store = ctx.store.clone();
        let parent = tokio::task::spawn_blocking(move || store.conversation(&id))
            .await??
            .and_then(|(_, msgs)| msgs.iter().rev().find(|m| !m.outbound).or(msgs.last()).map(|m| m.external_id.clone()))
            .filter(|id| !id.starts_with("applemail-row:"))
            .context("no message in this thread that Mail can reply to")?;
        script::reply(&strip_id(&parent), body).await
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        if !script::mail_running() {
            return Ok(());
        }
        let Ok(ctx) = self.context() else { return Ok(()) };
        let id = conversation.id.clone();
        let store = ctx.store.clone();
        let Some((_, msgs)) = tokio::task::spawn_blocking(move || store.conversation(&id)).await?? else { return Ok(()) };
        let ids: Vec<String> = msgs
            .iter()
            .rev()
            .filter(|m| !m.outbound && !m.external_id.starts_with("applemail-row:"))
            .take(10)
            .map(|m| strip_id(&m.external_id))
            .collect();
        if !ids.is_empty() {
            script::mark_read(&ids).await?;
        }
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub fn exists_at(root: &Path) -> bool {
    root.join("MailData/Envelope Index").exists()
}

mod script {
    use anyhow::bail;

    pub const REPLY: &str = "on run argv
    set mid to item 1 of argv
    set replyBody to item 2 of argv
    tell application \"Mail\"
        set hits to (every message of inbox whose message id is mid)
        if hits is {} then error \"That message is no longer in Mail's inbox.\"
        set r to reply (item 1 of hits) with opening window false
        set content of r to replyBody
        send r
    end tell
end run";

    pub const COMPOSE: &str = "on run argv
    set theSubject to item 1 of argv
    set theBody to item 2 of argv
    set toList to paragraphs of item 3 of argv
    set ccList to paragraphs of item 4 of argv
    tell application \"Mail\"
        set m to make new outgoing message with properties {subject:theSubject, content:theBody, visible:false}
        tell m
            repeat with a in toList
                if (a as text) is not \"\" then make new to recipient at end of to recipients with properties {address:(a as text)}
            end repeat
            repeat with a in ccList
                if (a as text) is not \"\" then make new cc recipient at end of cc recipients with properties {address:(a as text)}
            end repeat
        end tell
        send m
    end tell
end run";

    pub const MARK_READ: &str = "on run argv
    tell application \"Mail\"
        repeat with mid in argv
            set read status of (every message of inbox whose message id is (mid as text)) to true
        end repeat
    end tell
end run";

    #[cfg(target_os = "macos")]
    pub fn mail_running() -> bool {
        std::process::Command::new("/usr/bin/pgrep").args(["-x", "Mail"]).output().is_ok_and(|o| o.status.success())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn mail_running() -> bool {
        false
    }

    /// Builds the osascript argv. The `--` stops osascript parsing user text (a
    /// subject like "-hello") as one of its own options.
    pub(super) fn osascript_argv(script: &str, args: &[&str]) -> Vec<String> {
        let mut argv = vec!["-e".to_string(), script.to_string(), "--".to_string()];
        argv.extend(args.iter().map(|a| (*a).to_string()));
        argv
    }

    async fn osascript(script: &str, args: &[&str]) -> anyhow::Result<()> {
        if cfg!(test) {
            bail!("Mail scripting is disabled in tests");
        }
        let out = tokio::process::Command::new("/usr/bin/osascript")
            .args(osascript_argv(script, args))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .await?;
        if !out.status.success() {
            bail!("Mail refused: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    pub async fn reply(message_id: &str, body: &str) -> anyhow::Result<()> {
        osascript(REPLY, &[message_id, body]).await
    }

    pub async fn compose(to: &[String], cc: &[String], subject: &str, body: &str) -> anyhow::Result<()> {
        osascript(COMPOSE, &[subject, body, &to.join("\n"), &cc.join("\n")]).await
    }

    pub async fn mark_read(ids: &[String]) -> anyhow::Result<()> {
        let args: Vec<&str> = ids.iter().map(String::as_str).collect();
        osascript(MARK_READ, &args).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn osascript_argv_puts_double_dash_before_user_text() {
        let argv = script::osascript_argv(script::COMPOSE, &["-hello", "-body", "a@b.c", ""]);
        let dd = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(dd, 2);
        assert!(argv.iter().position(|a| a == "-hello").unwrap() > dd);
    }

    #[test]
    fn folders_from_mailbox_urls() {
        assert_eq!(folder_for("imap://ABC/INBOX"), Some(Folder::Inbox));
        assert_eq!(folder_for("ews://ABC/Inbox"), Some(Folder::Inbox));
        assert_eq!(folder_for("ews://ABC/Sent%20Items"), Some(Folder::Sent));
        assert_eq!(folder_for("imap://ABC/%5BGmail%5D/Sent%20Mail"), Some(Folder::Sent));
        assert_eq!(folder_for("local://ABC/Sent%20Messages"), Some(Folder::Sent));
        assert_eq!(folder_for("ews://ABC/Junk%20Email"), None);
        assert_eq!(folder_for("imap://ABC/Archive"), None);
    }

    #[test]
    fn emlx_payload_uses_the_length_prefix() {
        let raw = b"12\nSubject: hi\n<?xml plist?>";
        assert_eq!(emlx_payload(raw), Some(&b"Subject: hi\n"[..]));
        assert_eq!(emlx_payload(b"nope"), None);
    }

    #[test]
    fn threads_follow_mails_conversation_id() {
        assert_eq!(thread_key(42, Some("a@b"), 7), "applemail:42");
        assert_eq!(thread_key(0, Some("a@b"), 7), "a@b");
        assert_eq!(thread_key(0, None, 7), "applemail-row:7");
        assert_eq!(strip_id("<x@y.z>"), "x@y.z");
    }

    fn fixture(dir: &Path) {
        let data = dir.join("MailData");
        std::fs::create_dir_all(&data).unwrap();
        let db = Connection::open(data.join("Envelope Index")).unwrap();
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
             INSERT INTO mailboxes VALUES (1, 'imap://A/INBOX'), (2, 'imap://A/Sent%20Messages'), (3, 'imap://A/Junk');
             INSERT INTO subjects VALUES (1, 'Lunch Thursday?');
             INSERT INTO addresses VALUES (1, 'sam@example.com', 'Sam Rivera'), (2, 'me@example.com', 'Me');
             INSERT INTO summaries VALUES (1, 'are you free thursday');
             INSERT INTO message_global_data VALUES (1, '<m1@example.com>'), (2, '<m2@example.com>'), (3, '<m3@example.com>');
             INSERT INTO messages VALUES (10, 77, 1, 1, '', 1, 1, strftime('%s','now') - 60, 0, 0, 0, 1);
             INSERT INTO messages VALUES (11, 77, 2, 2, 'Re: ', 1, NULL, strftime('%s','now') - 30, 0, 1, 0, 2);
             INSERT INTO messages VALUES (12, 78, 3, 1, '', 1, 1, strftime('%s','now') - 30, 0, 0, 0, 3);
             INSERT INTO recipients VALUES (1, 10, 2, 0, 0), (2, 11, 1, 0, 0);",
        )
        .unwrap();
        let msgs = dir.join("A/INBOX.mbox/U/Data/Messages");
        std::fs::create_dir_all(&msgs).unwrap();
        let mime = "Message-ID: <m1@example.com>\r\nFrom: Sam Rivera <sam@example.com>\r\nTo: me@example.com\r\nSubject: Lunch Thursday?\r\n\r\nare you free thursday for lunch?\r\n";
        std::fs::write(msgs.join("10.emlx"), format!("{}\n{mime}<?xml version=\"1.0\"?><plist/>", mime.len())).unwrap();
    }

    #[test]
    fn reads_inbox_and_sent_into_one_thread() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let db = reader.open().unwrap();
        let folders = reader.folders(&db).unwrap();
        assert_eq!(folders.len(), 2);
        let rows = reader.rows(&db, &folders, None, 0).unwrap();
        assert_eq!(rows.iter().map(|r| r.rowid).collect::<Vec<_>>(), vec![10, 11]);
        let rcpt = reader.recipients(&db, &[10, 11]).unwrap();
        let src = reader.source(10);
        let inbound = to_incoming(&rows[0], Folder::Inbox, src.as_deref(), &rcpt[&10]);
        assert_eq!(inbound.external_id, "m1@example.com");
        assert_eq!(inbound.thread_key, "applemail:77");
        assert_eq!(inbound.sender_name, "Sam Rivera");
        assert_eq!(inbound.body, "are you free thursday for lunch?");
        assert!(!inbound.outbound && !inbound.read);
        assert_eq!(inbound.participants, vec!["me@example.com".to_string(), "sam@example.com".into()]);
        let sent = to_incoming(&rows[1], Folder::Sent, reader.source(11).as_deref(), &rcpt[&11]);
        assert_eq!(sent.thread_key, "applemail:77");
        assert!(sent.outbound && sent.read);
        assert_eq!(sent.subject.as_deref(), Some("Re: Lunch Thursday?"));
        assert_eq!(sent.body, "");
        let recent = reader.inbox_recent(10, true).unwrap();
        assert_eq!(recent.iter().map(|r| r.rowid).collect::<Vec<_>>(), vec![10]);
        let (found, folder, src) = reader.find("<m1@example.com>").unwrap().unwrap();
        assert_eq!((found.rowid, folder), (10, Folder::Inbox));
        assert!(src.is_some());
        assert!(reader.find("nope@example.com").unwrap().is_none());
        let after = reader.rows(&db, &folders, Some(10), 0).unwrap();
        assert_eq!(after.len(), 1);
        let unread = reader.unread_by_conversation(&db, &folders, 0).unwrap();
        assert_eq!(unread.get(&77), Some(&1));
    }

    #[test]
    #[ignore]
    fn live_counts_only() {
        let reader = Reader::new(default_root());
        let db = reader.open().unwrap();
        let folders = reader.folders(&db).unwrap();
        let since = chrono::Utc::now().timestamp() - INITIAL_DAYS * 86_400;
        let started = std::time::Instant::now();
        let rows = reader.rows(&db, &folders, None, since).unwrap();
        let ids: Vec<i64> = rows.iter().map(|r| r.rowid).collect();
        let rcpt = reader.recipients(&db, &ids).unwrap();
        let msgs: Vec<IncomingMessage> = rows
            .iter()
            .map(|r| to_incoming(r, folders[&r.mailbox], reader.source(r.rowid).as_deref(), rcpt.get(&r.rowid).map(Vec::as_slice).unwrap_or(&[])))
            .collect();
        let threads: BTreeSet<&str> = msgs.iter().map(|m| m.thread_key.as_str()).collect();
        let with_body = msgs.iter().filter(|m| !m.body.trim().is_empty()).count();
        let html = msgs.iter().filter(|m| m.html.is_some()).count();
        let out = msgs.iter().filter(|m| m.outbound).count();
        let unread = msgs.iter().filter(|m| !m.read).count();
        let ids_ok = msgs.iter().filter(|m| !m.external_id.starts_with("applemail-row:")).count();
        eprintln!(
            "folders={} rows={} threads={} body={} html={} outbound={} unread={} message_ids={} files_indexed={} took={:?}",
            folders.len(), msgs.len(), threads.len(), with_body, html, out, unread, ids_ok, reader.files.lock().len(), started.elapsed()
        );
    }

    fn harness(dir: &Path) -> (Arc<Store>, Context, tokio::sync::mpsc::UnboundedReceiver<birdsong_core::EngineEvent>) {
        let store = Arc::new(Store::open(dir.join("store.db")).unwrap());
        let account = Account {
            id: "applemail".into(),
            kind: birdsong_core::AccountKind::Email,
            label: "Apple Mail".into(),
            self_handle: "me@example.com".into(),
            color_hex: String::new(),
        };
        store.upsert_account(&account).unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = Context::new(store.clone(), &account, tx);
        (store, ctx, rx)
    }

    #[test]
    fn failed_store_write_holds_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let (_store, ctx, _rx) = harness(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let raw = Connection::open(dir.path().join("store.db")).unwrap();
        raw.execute_batch("CREATE TRIGGER fail_ingest BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'disk full'); END;")
            .unwrap();
        let mut state = SyncState::default();
        assert!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).is_err());
        assert_eq!(ctx.cursor(CURSOR), None);
        raw.execute_batch("DROP TRIGGER fail_ingest;").unwrap();
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 2);
        assert_eq!(ctx.cursor(CURSOR).as_deref(), Some("11"));
    }

    #[test]
    fn rows_without_a_file_are_held_back() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let (store, ctx, _rx) = harness(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let mut state = SyncState::default();
        AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap();
        assert_eq!(ctx.cursor(CURSOR).as_deref(), Some("11"));

        let index = Connection::open(dir.path().join("MailData/Envelope Index")).unwrap();
        index
            .execute_batch(
                "INSERT INTO message_global_data VALUES (4, '<m4@example.com>'), (5, '<m5@example.com>');
                 INSERT INTO messages VALUES (13, 79, 1, 1, '', 1, 1, strftime('%s','now'), 0, 0, 0, 4);
                 INSERT INTO messages VALUES (14, 80, 1, 1, '', 1, 1, strftime('%s','now'), 0, 0, 0, 5);",
            )
            .unwrap();
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 0);
        assert_eq!(ctx.cursor(CURSOR).as_deref(), Some("11"));
        assert!(state.missing_since.contains_key(&13));

        let msgs = dir.path().join("A/INBOX.mbox/U/Data/Messages");
        let mime = "Message-ID: <m4@example.com>\r\nFrom: sam@example.com\r\nSubject: Full\r\n\r\nthe full body\r\n";
        std::fs::write(msgs.join("13.emlx"), format!("{}\n{mime}", mime.len())).unwrap();
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 0, "reindex is rate limited");
        *reader.last_reindex.lock() = None;
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 1);
        assert_eq!(ctx.cursor(CURSOR).as_deref(), Some("13"));
        let conv = store.conversation_by_external("applemail", "applemail:79").unwrap().unwrap();
        let (_, stored) = store.conversation(&conv.id).unwrap().unwrap();
        assert_eq!(stored[0].body, "the full body");

        *state.missing_since.get_mut(&14).unwrap() -= HOLD_MISSING;
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 1);
        assert_eq!(ctx.cursor(CURSOR).as_deref(), Some("14"));
        assert!(state.missing_since.is_empty());
    }

    #[test]
    fn scripts_never_run_in_tests() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert!(rt.block_on(script::reply("x", "y")).is_err());
        assert!(script::REPLY.contains("with opening window false"));
        assert!(script::COMPOSE.contains("visible:false"));
    }
}
