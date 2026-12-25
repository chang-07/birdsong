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

fn max_rowid(db: &Connection) -> anyhow::Result<i64> {
    Ok(db.query_row("SELECT COALESCE(MAX(ROWID), 0) FROM messages", [], |r| r.get(0))?)
}

pub fn mailbox_dir(root: &Path, url: &str) -> Option<PathBuf> {
    let parsed = url::Url::parse(url).ok()?;
    let mut dir = root.join(parsed.host_str().filter(|h| !h.is_empty())?);
    let mut any = false;
    for seg in parsed.path_segments()?.filter(|s| !s.is_empty()) {
        let name = percent_encoding::percent_decode_str(seg).decode_utf8().ok()?;
        if name.contains('/') || name == ".." || name == "." {
            return None;
        }
        dir.push(format!("{name}.mbox"));
        any = true;
    }
    any.then_some(dir)
}

fn scan(start: &Path, nested: bool, files: &mut HashMap<i64, PathBuf>) -> usize {
    let mut found = 0;
    let mut stack = vec![start.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "MailData" && (nested || !name.ends_with(".mbox")) {
                    stack.push(path);
                }
            } else if let Some(stem) = name.strip_suffix(".emlx") {
                found += 1;
                let partial = stem.ends_with(".partial");
                if let Ok(id) = stem.trim_end_matches(".partial").parse::<i64>()
                    && (!partial || !files.get(&id).is_some_and(|p| !p.to_string_lossy().ends_with(".partial.emlx")))
                {
                    files.insert(id, path);
                }
            }
        }
    }
    found
}

const RESCAN_MAILBOX_EVERY: Duration = Duration::from_secs(10);

pub struct Reader {
    root: PathBuf,
    files: Mutex<HashMap<i64, PathBuf>>,
    last_reindex: Mutex<Option<Instant>>,
    dirs: Mutex<HashMap<i64, PathBuf>>,
    scanned: Mutex<HashMap<PathBuf, (Instant, usize)>>,
}

#[derive(Debug, Default)]
pub struct SyncState {
    pub unread_seen: HashMap<i64, i64>,
    pub missing_since: HashMap<i64, Instant>,
    db: Option<(Connection, Option<(u64, u64)>)>,
    version: Option<i64>,
}

fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

impl Reader {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            files: Mutex::new(HashMap::new()),
            last_reindex: Mutex::new(None),
            dirs: Mutex::new(HashMap::new()),
            scanned: Mutex::new(HashMap::new()),
        }
    }

    pub fn index_path(&self) -> PathBuf {
        self.root.join("MailData/Envelope Index")
    }

    pub fn open(&self) -> anyhow::Result<Connection> {
        let path = self.index_path();
        if let Err(e) = std::fs::metadata(&path) {
            // Without Full Disk Access macOS refuses even to stat the index, which is not the same as no mail.
            if e.kind() == std::io::ErrorKind::PermissionDenied || root_refused(&self.root) {
                bail!("Birdsong cannot read Apple Mail: grant it Full Disk Access in System Settings > Privacy & Security");
            }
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
        let rows: Vec<(i64, String)> = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?.filter_map(Result::ok).collect();
        *self.dirs.lock() = rows.iter().filter_map(|(id, url)| mailbox_dir(&self.root, url).map(|d| (*id, d))).collect();
        Ok(rows.into_iter().filter_map(|(id, url)| folder_for(&url).map(|f| (id, f))).collect())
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
        let source = self.source_in(row.rowid, row.mailbox);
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
        scan(&self.root, true, &mut files);
        *self.files.lock() = files;
    }

    fn rescan_mailbox(&self, mailbox: i64) -> bool {
        let Some(dir) = self.dirs.lock().get(&mailbox).cloned() else { return false };
        if !dir.is_dir() {
            return false;
        }
        if let Some((at, found)) = self.scanned.lock().get(&dir)
            && at.elapsed() < RESCAN_MAILBOX_EVERY
        {
            return *found > 0;
        }
        let found = scan(&dir, false, &mut self.files.lock());
        self.scanned.lock().insert(dir, (Instant::now(), found));
        found > 0
    }

    fn has_file(&self, rowid: i64) -> bool {
        self.files.lock().contains_key(&rowid)
    }

    fn read(&self, rowid: i64) -> Option<Vec<u8>> {
        let path = self.files.lock().get(&rowid).cloned()?;
        match std::fs::read(&path) {
            Ok(data) => emlx_payload(&data).map(<[u8]>::to_vec),
            Err(_) => {
                self.files.lock().remove(&rowid);
                None
            }
        }
    }

    pub fn source(&self, rowid: i64) -> Option<Vec<u8>> {
        self.read(rowid).or_else(|| {
            self.reindex();
            self.read(rowid)
        })
    }

    pub fn source_in(&self, rowid: i64, mailbox: i64) -> Option<Vec<u8>> {
        self.read(rowid).or_else(|| {
            if !self.rescan_mailbox(mailbox) {
                self.reindex();
            }
            self.read(rowid)
        })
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
        let identity = file_identity(&reader.index_path());
        let (db, held) = match state.db.take() {
            Some((db, held)) if held == identity => (db, held),
            _ => {
                state.version = None;
                (reader.open()?, identity)
            }
        };
        let result = Self::sync_with(reader, &db, ctx, state);
        if result.is_ok() {
            state.db = Some((db, held));
        } else {
            state.version = None;
        }
        result
    }

    fn sync_with(reader: &Reader, db: &Connection, ctx: &Context, state: &mut SyncState) -> anyhow::Result<usize> {
        let version: i64 = db.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        if state.version == Some(version) && state.missing_since.is_empty() {
            return Ok(0);
        }
        let delivered = Self::sync_changes(reader, db, ctx, state)?;
        state.version = Some(version);
        Ok(delivered)
    }

    fn sync_changes(reader: &Reader, db: &Connection, ctx: &Context, state: &mut SyncState) -> anyhow::Result<usize> {
        #[cfg(test)]
        tests::PASSES.with(|n| n.set(n.get() + 1));
        let folders = reader.folders(db)?;
        let since = chrono::Utc::now().timestamp() - INITIAL_DAYS * 86_400;
        let after = ctx.cursor(CURSOR).and_then(|c| c.parse::<i64>().ok());
        let rows = reader.rows(db, &folders, after, since)?;
        let rowids: Vec<i64> = rows.iter().map(|r| r.rowid).collect();
        let recipients = reader.recipients(db, &rowids)?;
        let mut batch: Vec<IncomingMessage> = Vec::with_capacity(rows.len());
        let mut cursor = after;
        for (i, r) in rows.iter().enumerate() {
            let Some(folder) = folders.get(&r.mailbox).copied() else { continue };
            let source = reader.source_in(r.rowid, r.mailbox);
            if source.is_none() && after.is_some() {
                let first = *state.missing_since.entry(r.rowid).or_insert_with(Instant::now);
                if first.elapsed() < HOLD_MISSING {
                    // Start the hold for every later row still without a file now, so N missing
                    // rows wait one hold in all rather than one each in turn.
                    let now = Instant::now();
                    for later in rows.iter().skip(i + 1).filter(|l| !reader.has_file(l.rowid)) {
                        state.missing_since.entry(later.rowid).or_insert(now);
                    }
                    break;
                }
            }
            state.missing_since.remove(&r.rowid);
            batch.push(to_incoming(r, folder, source.as_deref(), recipients.get(&r.rowid).map(Vec::as_slice).unwrap_or(&[])));
            cursor = Some(r.rowid);
        }
        let delivered = ctx.try_deliver_batch(&batch)?;
        // With nothing inside the first window, start after the newest row rather than at 0,
        // which would walk the whole history in on later passes.
        let start = || after.is_none().then(|| max_rowid(db)).transpose();
        if let Some(max) = cursor.map_or_else(start, |c| Ok(Some(c)))? {
            ctx.set_cursor(CURSOR, &max.to_string());
            state.missing_since.retain(|id, _| *id > max);
        }
        let mut changed = false;
        for (conv, unread) in reader.unread_by_conversation(db, &folders, since)? {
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

/// Whether macOS refuses to list the mail folder (or its parent), the sign that Full Disk Access is off.
fn root_refused(root: &Path) -> bool {
    [Some(root), root.parent()]
        .into_iter()
        .flatten()
        .any(|dir| std::fs::read_dir(dir).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied))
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

    /// How long a script may wait for Mail. An unanswered Automation consent
    /// dialog blocks osascript; without a limit a send would stay "sending" forever.
    pub(super) const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    /// Turns osascript's error output into a message a person can act on.
    /// -1743 means macOS has not allowed Birdsong to control Mail.
    pub(super) fn explain_failure(stderr: &str) -> String {
        if stderr.contains("-1743") {
            "Allow Birdsong to control Mail in System Settings › Privacy & Security › Automation, then retry.".to_string()
        } else {
            format!("Mail refused: {}", stderr.trim())
        }
    }

    pub(super) fn timeout_message() -> String {
        format!(
            "Mail did not answer in {} seconds. If macOS asks to let Birdsong control Mail, allow it in System Settings › Privacy & Security › Automation. Check Mail's Sent folder before you retry: the email may have gone out.",
            TIMEOUT.as_secs()
        )
    }

    async fn osascript(script: &str, args: &[&str]) -> anyhow::Result<()> {
        if cfg!(test) {
            bail!("Mail scripting is disabled in tests");
        }
        let run = tokio::process::Command::new("/usr/bin/osascript")
            .args(osascript_argv(script, args))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            // On timeout the future is dropped; this stops osascript with it.
            .kill_on_drop(true)
            .output();
        let Ok(out) = tokio::time::timeout(TIMEOUT, run).await else { bail!("{}", timeout_message()) };
        let out = out?;
        if !out.status.success() {
            bail!("{}", explain_failure(&String::from_utf8_lossy(&out.stderr)));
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
    fn automation_denied_gets_a_plain_message() {
        let denied = "execution error: Not authorized to send Apple events to Mail. (-1743)";
        assert!(script::explain_failure(denied).starts_with("Allow Birdsong to control Mail in System Settings › Privacy & Security › Automation"));
        assert_eq!(script::explain_failure(" boom\n"), "Mail refused: boom");
        assert!(script::timeout_message().starts_with("Mail did not answer in 30 seconds"));
    }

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
        assert!(state.missing_since.contains_key(&14), "later missing rows start their hold in the same pass");

        let msgs = dir.path().join("A/INBOX.mbox/U/Data/Messages");
        let mime = "Message-ID: <m4@example.com>\r\nFrom: sam@example.com\r\nSubject: Full\r\n\r\nthe full body\r\n";
        std::fs::write(msgs.join("13.emlx"), format!("{}\n{mime}", mime.len())).unwrap();
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 0, "mailbox rescans are rate limited");
        reader.scanned.lock().clear();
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
    fn no_recent_rows_starts_after_the_newest_row() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let index = Connection::open(dir.path().join("MailData/Envelope Index")).unwrap();
        index.execute_batch("UPDATE messages SET date_received = 1000;").unwrap();
        let (_store, ctx, _rx) = harness(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let mut state = SyncState::default();
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 0);
        assert_eq!(ctx.cursor(CURSOR).as_deref(), Some("12"));
    }

    #[test]
    fn a_refused_mail_folder_reports_full_disk_access() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("V10");
        std::fs::create_dir_all(root.join("MailData")).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
        let err = Reader::new(root.clone()).open().unwrap_err().to_string();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("Full Disk Access"), "{err}");
        let empty = dir.path().join("none");
        let err = Reader::new(empty).open().unwrap_err().to_string();
        assert!(err.contains("no mail"), "{err}");
    }

    thread_local! {
        pub(super) static PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn passes() -> usize {
        PASSES.with(std::cell::Cell::get)
    }

    fn add_inbox(dir: &Path, rowid: i64, with_file: bool) {
        let index = Connection::open(dir.join("MailData/Envelope Index")).unwrap();
        index
            .execute_batch(&format!(
                "INSERT INTO message_global_data VALUES ({rowid}, '<n{rowid}@example.com>');
                 INSERT INTO messages VALUES ({rowid}, {rowid}, 1, 1, '', 1, 1, strftime('%s','now'), 0, 0, 0, {rowid});"
            ))
            .unwrap();
        if with_file {
            let mime = format!("Message-ID: <n{rowid}@example.com>\r\nFrom: sam@example.com\r\nSubject: New\r\n\r\nbody {rowid}\r\n");
            let msgs = dir.join("A/INBOX.mbox/U/Data/Messages");
            std::fs::write(msgs.join(format!("{rowid}.emlx")), format!("{}\n{mime}", mime.len())).unwrap();
        }
    }

    #[test]
    fn mailbox_urls_map_to_their_folders_on_disk() {
        let root = Path::new("/r");
        assert_eq!(mailbox_dir(root, "imap://A/INBOX"), Some(PathBuf::from("/r/A/INBOX.mbox")));
        assert_eq!(mailbox_dir(root, "ews://U-1/Archives/2026"), Some(PathBuf::from("/r/U-1/Archives.mbox/2026.mbox")));
        assert_eq!(mailbox_dir(root, "imap://A/Sent%20Messages"), Some(PathBuf::from("/r/A/Sent Messages.mbox")));
        assert_eq!(mailbox_dir(root, "imap://A/a%2Fb"), None);
        assert_eq!(mailbox_dir(root, "imap://A/"), None);
        assert_eq!(mailbox_dir(root, "not a url"), None);
    }

    #[test]
    fn quiet_passes_skip_the_index_and_changes_are_seen() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let (_store, ctx, _rx) = harness(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let mut state = SyncState::default();
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 2);
        let before = passes();
        for _ in 0..3 {
            assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 0);
        }
        assert_eq!(passes(), before, "nothing changed, nothing read");
        add_inbox(dir.path(), 20, true);
        reader.scanned.lock().clear();
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 1);
        assert_eq!(passes(), before + 1);

        let index = Connection::open(dir.path().join("MailData/Envelope Index")).unwrap();
        index.execute_batch("UPDATE messages SET read = 1 WHERE ROWID = 10;").unwrap();
        AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap();
        assert_eq!(passes(), before + 2, "a read-state change still gets a pass");
    }

    #[test]
    fn new_mail_is_found_by_rescanning_only_its_mailbox() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let (_store, ctx, _rx) = harness(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let mut state = SyncState::default();
        AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap();
        let elsewhere = dir.path().join("A/Archive.mbox/U/Data/Messages");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("99.emlx"), "3\nabc").unwrap();
        *reader.last_reindex.lock() = Some(Instant::now());
        reader.scanned.lock().clear();
        add_inbox(dir.path(), 20, true);
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 1);
        assert_eq!(ctx.cursor(CURSOR).as_deref(), Some("20"));
        assert!(state.missing_since.is_empty());
        assert!(!reader.files.lock().contains_key(&99), "other mailboxes are not walked");
    }

    #[test]
    fn an_unmapped_mailbox_falls_back_to_the_full_walk() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let db = reader.open().unwrap();
        reader.folders(&db).unwrap();
        let odd = dir.path().join("Elsewhere/U/Data/Messages");
        std::fs::create_dir_all(&odd).unwrap();
        let mime = "Subject: x\r\n\r\nfound\r\n";
        std::fs::write(odd.join("12.emlx"), format!("{}\n{mime}", mime.len())).unwrap();
        assert!(reader.source_in(12, 3).is_some(), "Junk.mbox does not exist on disk");
        std::fs::create_dir_all(dir.path().join("A/Junk.mbox")).unwrap();
        reader.files.lock().clear();
        *reader.last_reindex.lock() = None;
        assert!(reader.source_in(12, 3).is_some(), "an empty mailbox folder means the mapping is wrong");
    }

    #[test]
    fn a_replaced_index_is_reopened() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path());
        let (_store, ctx, _rx) = harness(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let mut state = SyncState::default();
        AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap();
        let path = reader.index_path();
        let copy = dir.path().join("copy.db");
        std::fs::copy(&path, &copy).unwrap();
        let index = Connection::open(&copy).unwrap();
        index
            .execute_batch(
                "INSERT INTO message_global_data VALUES (30, '<n30@example.com>');
                 INSERT INTO messages VALUES (30, 30, 1, 1, '', 1, 1, strftime('%s','now'), 0, 0, 0, 30);",
            )
            .unwrap();
        drop(index);
        std::fs::rename(&copy, &path).unwrap();
        let mime = "Message-ID: <n30@example.com>\r\nSubject: x\r\n\r\nbody\r\n";
        std::fs::write(dir.path().join("A/INBOX.mbox/U/Data/Messages/30.emlx"), format!("{}\n{mime}", mime.len())).unwrap();
        reader.scanned.lock().clear();
        assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 1);
    }

    fn big_fixture(dir: &Path, boxes: usize, per_box: i64, inbox_rows: i64) {
        fixture(dir);
        let index = Connection::open(dir.join("MailData/Envelope Index")).unwrap();
        index.execute_batch("BEGIN;").unwrap();
        for b in 0..boxes {
            index.execute("INSERT INTO mailboxes VALUES (?1, ?2)", rusqlite::params![100 + b as i64, format!("imap://A/Box{b}")]).unwrap();
            let msgs = dir.join(format!("A/Box{b}.mbox/U/Data/{}/Messages", b % 10));
            std::fs::create_dir_all(&msgs).unwrap();
            for i in 0..per_box {
                std::fs::write(msgs.join(format!("{}.emlx", 1_000_000 + b as i64 * per_box + i)), "3\nabc").unwrap();
            }
        }
        let msgs = dir.join("A/INBOX.mbox/U/Data/Messages");
        let mime = "Subject: x\r\n\r\nbody\r\n";
        for r in 1000..1000 + inbox_rows {
            index
                .execute_batch(&format!(
                    "INSERT INTO message_global_data VALUES ({r}, '<b{r}@example.com>');
                     INSERT INTO messages VALUES ({r}, {r}, 1, 1, '', 1, 1, strftime('%s','now') - 3600, 0, 0, 0, {r});"
                ))
                .unwrap();
            std::fs::write(msgs.join(format!("{r}.emlx")), format!("{}\n{mime}", mime.len())).unwrap();
        }
        index.execute_batch("COMMIT;").unwrap();
    }

    fn expire_scans(reader: &Reader) {
        *reader.last_reindex.lock() = None;
        reader.scanned.lock().clear();
    }

    fn median(mut v: Vec<Duration>) -> Duration {
        v.sort();
        v[v.len() / 2]
    }

    #[test]
    #[ignore]
    fn bench_apple_mail_passes() {
        let dir = tempfile::tempdir().unwrap();
        big_fixture(dir.path(), 20, 2500, 2000);
        let (_store, ctx, _rx) = harness(dir.path());
        let reader = Reader::new(dir.path().to_path_buf());
        let mut state = SyncState::default();
        let t = Instant::now();
        AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap();
        eprintln!("first pass (2000 inbox rows, 50k emlx on disk): {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        let idle: Vec<Duration> = (0..7)
            .map(|_| {
                let t = Instant::now();
                AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap();
                t.elapsed()
            })
            .collect();
        eprintln!("idle pass: {:.2} ms", median(idle).as_secs_f64() * 1000.0);
        let fresh: Vec<Duration> = (0..7)
            .map(|i| {
                add_inbox(dir.path(), 5000 + i, true);
                expire_scans(&reader);
                let t = Instant::now();
                assert_eq!(AppleMailConnector::sync_once(&reader, &ctx, &mut state).unwrap(), 1);
                t.elapsed()
            })
            .collect();
        eprintln!("new message, file not indexed yet: {:.1} ms", median(fresh).as_secs_f64() * 1000.0);
    }

    #[test]
    fn scripts_never_run_in_tests() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert!(rt.block_on(script::reply("x", "y")).is_err());
        assert!(script::REPLY.contains("with opening window false"));
        assert!(script::COMPOSE.contains("visible:false"));
    }
}
