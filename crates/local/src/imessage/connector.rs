use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Store};
use rusqlite::Connection;
use notify::{EventKind, RecursiveMode, Watcher};
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::{Chat, Item, Reader, THREAD_TITLE_PREFIX, tapback_emoji};
use crate::contacts::ContactBook;
use crate::avatars::AvatarDirectory;

const FIRST_PASS: i64 = 40;
const LIVE_PASS: i64 = 20;
const PAGE: i64 = 200;
const HIGH_WATER: &str = "high_water";
const DEBOUNCE: Duration = Duration::from_millis(250);
/// With the kqueue watch armed, new rows wake the loop within `DEBOUNCE`; this poll
/// only covers a watch gone stale (Messages recreating chat.db-wal) until the next
/// re-arm, so it can be slow.
const SAFETY_POLL: Duration = Duration::from_secs(30);
const RECEIPT_WINDOW_MS: i64 = 3 * 24 * 3600 * 1000;
const ATTACH_WAIT: Duration = Duration::from_secs(20);
/// Newest message rows checked for edits and unsends on each change. Messages
/// can be edited for 15 minutes and unsent for 2, so recent rows are enough.
const CHANGE_WINDOW: i64 = 5_000;

#[derive(Default)]
struct SyncState {
    last_row_id: HashMap<String, i64>,
    tapback_hw: i64,
    tapback_chats: HashSet<String>,
    reactions: HashMap<String, HashMap<String, BTreeMap<String, String>>>,
    receipts: HashMap<String, (i64, i64)>,
    fingerprint: Option<(i64, i64)>,
    unread: HashMap<String, i64>,
    avatar_book: Option<Arc<ContactBook>>,
    avatar_done: HashSet<String>,
    /// Edits and unsends already applied: message guid to its change time.
    changes: HashMap<String, i64>,
}

fn chat_key(guid: &str) -> String {
    format!("chat:{guid}")
}

struct Inner {
    account: Account,
    reader: Reader,
    backfill_chats: i64,
    state: Mutex<SyncState>,
    avatars: Arc<AvatarDirectory>,
    db: Mutex<Option<Held>>,
}

struct Held {
    conn: Connection,
    file: (u64, u64),
    version: Option<i64>,
    /// `Reader::changes_query` for this database, once known.
    changes_sql: Option<Option<String>>,
}

fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

pub struct IMessageConnector {
    inner: Arc<Inner>,
    poll_interval: Duration,
    kick: Arc<Notify>,
    allow_send: bool,
}

impl IMessageConnector {
    pub fn new(account: Account) -> Self {
        Self::with_reader(account, Reader::new(), Duration::from_secs(5), 60)
    }

    pub fn with_reader(account: Account, reader: Reader, poll_interval: Duration, backfill_chats: i64) -> Self {
        Self {
            inner: Arc::new(Inner {
                account,
                reader,
                backfill_chats,
                state: Mutex::new(SyncState::default()),
                avatars: AvatarDirectory::shared(),
                db: Mutex::new(None),
            }),
            poll_interval,
            kick: Arc::new(Notify::new()),
            allow_send: true,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(account: Account, reader: Reader, avatars: Arc<AvatarDirectory>) -> Self {
        let mut c = Self::with_reader(account, reader, Duration::from_millis(50), 60);
        if let Some(inner) = Arc::get_mut(&mut c.inner) {
            inner.avatars = avatars;
        }
        c.allow_send = false;
        c
    }

    pub fn reader(&self) -> &Reader {
        &self.inner.reader
    }

    #[cfg(test)]
    pub(crate) fn with_backfill(mut self, chats: i64) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.backfill_chats = chats;
        }
        self
    }

    #[cfg(test)]
    pub(crate) fn sync_blocking(&self, ctx: &Context, per_chat: i64) -> anyhow::Result<usize> {
        self.inner.sync(ctx, per_chat)
    }

    #[cfg(test)]
    pub(crate) fn tracked_receipts(&self) -> usize {
        self.inner.state.lock().receipts.len()
    }

    async fn confirm_attached(&self, chat_guid: &str, since: birdsong_core::Millis) -> anyhow::Result<()> {
        let deadline = tokio::time::Instant::now() + ATTACH_WAIT;
        loop {
            let (inner, guid) = (self.inner.clone(), chat_guid.to_string());
            let sent = tokio::task::spawn_blocking(move || inner.reader.sent_files_since(&guid, since)).await??;
            if sent > 0 {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("Messages sent the message without the file. Try again, or drag the file into Messages");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    pub fn refresh(&self) {
        self.kick.notify_one();
    }

    pub(crate) async fn sync_once(&self, ctx: &Context, per_chat: i64) -> anyhow::Result<usize> {
        let inner = self.inner.clone();
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || inner.sync(&ctx, per_chat)).await?
    }
}

impl Inner {
    fn sync(&self, ctx: &Context, per_chat: i64) -> anyhow::Result<usize> {
        let mut slot = self.db.lock();
        let file = file_identity(self.reader.path());
        if slot.as_ref().is_some_and(|h| Some(h.file) != file) {
            *slot = None;
            let mut st = self.state.lock();
            st.fingerprint = None;
            st.tapback_hw = 0;
            st.tapback_chats.clear();
            st.reactions.clear();
        }
        let held = match slot.as_mut() {
            Some(h) => h,
            None => {
                let conn = self.reader.open()?;
                slot.insert(Held { conn, file: file.unwrap_or_default(), version: None, changes_sql: None })
            }
        };
        let result = self.sync_with(ctx, held, per_chat);
        if result.is_err() {
            *slot = None;
        }
        result
    }

    fn sync_with(&self, ctx: &Context, held: &mut Held, per_chat: i64) -> anyhow::Result<usize> {
        let db = &held.conn;
        let version: i64 = db.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        if held.version == Some(version) && self.state.lock().fingerprint.is_some() {
            return Ok(0);
        }
        let print = Reader::fingerprint(db)?;
        let mut delivered = 0;
        let mut failure = None;
        if self.state.lock().fingerprint != Some(print) {
            let names = self.reader.contacts();
            let high_water = ctx.cursor(HIGH_WATER).and_then(|v| v.parse::<i64>().ok());
            let chats = Reader::recent_chats(db, &names, None, self.backfill_chats)?;
            let listed: Vec<Chat> = chats.iter().map(|(c, _)| c.clone()).collect();
            self.register_avatars(&names, &listed);
            for (chat, top) in &chats {
                match self.sync_chat(ctx, db, &names, chat, *top, per_chat, high_water) {
                    Ok(n) => delivered += n,
                    Err(e) => {
                        failure.get_or_insert(e);
                    }
                }
            }
            self.apply_tapbacks(ctx, db, &listed, print.0);
            self.apply_unread(ctx, &listed);
            if failure.is_none() {
                if high_water != Some(print.0) {
                    ctx.set_cursor(HIGH_WATER, &print.0.to_string());
                }
                self.state.lock().fingerprint = Some(print);
            }
        }
        self.apply_receipts(ctx, db);
        if held.changes_sql.is_none() {
            held.changes_sql = Some(Reader::changes_query(&held.conn)?);
        }
        if let Some(Some(sql)) = &held.changes_sql {
            self.apply_changes(ctx, &held.conn, sql, print.0);
        }
        match failure {
            Some(e) => Err(e),
            None => {
                held.version = Some(version);
                Ok(delivered)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_chat(
        &self,
        ctx: &Context,
        db: &Connection,
        names: &ContactBook,
        chat: &Chat,
        top: i64,
        per_chat: i64,
        high_water: Option<i64>,
    ) -> anyhow::Result<usize> {
        let mut delivered = 0;
        let mut after = match (self.chat_cursor(ctx, &chat.guid), high_water) {
            (Some(cursor), _) if cursor >= top => return Ok(0),
            (Some(cursor), _) => cursor,
            (None, seen) => {
                let newest = Reader::page_in(db, names, &chat.guid, 0, per_chat, true)?;
                delivered += self.deliver(ctx, chat, &newest.items)?;
                let Some(seen) = seen else {
                    if let Some(top) = newest.top {
                        self.save_cursor(ctx, &chat.guid, top);
                    }
                    return Ok(delivered);
                };
                seen
            }
        };
        loop {
            let page = Reader::page_in(db, names, &chat.guid, after, PAGE, false)?;
            delivered += self.deliver(ctx, chat, &page.items)?;
            let Some(top) = page.top else { break };
            after = after.max(top);
            self.save_cursor(ctx, &chat.guid, after);
            if i64::try_from(page.scanned).unwrap_or(i64::MAX) < PAGE {
                break;
            }
        }
        self.save_cursor(ctx, &chat.guid, after.max(top));
        Ok(delivered)
    }

    fn chat_cursor(&self, ctx: &Context, guid: &str) -> Option<i64> {
        if let Some(v) = self.state.lock().last_row_id.get(guid) {
            return Some(*v);
        }
        let v = ctx.cursor(&chat_key(guid))?.parse::<i64>().ok()?;
        self.state.lock().last_row_id.insert(guid.to_string(), v);
        Some(v)
    }

    fn save_cursor(&self, ctx: &Context, guid: &str, row_id: i64) {
        let prev = self.state.lock().last_row_id.insert(guid.to_string(), row_id);
        if prev != Some(row_id) {
            ctx.set_cursor(&chat_key(guid), &row_id.to_string());
        }
    }

    fn deliver(&self, ctx: &Context, chat: &Chat, items: &[Item]) -> anyhow::Result<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut participants = chat.participants.clone();
        participants.push(self.account.self_handle.clone());
        let batch: Vec<IncomingMessage> = items
            .iter()
            .map(|m| IncomingMessage {
                external_id: m.guid.clone(),
                thread_key: chat.guid.clone(),
                thread_title: format!("{THREAD_TITLE_PREFIX}{}", chat.title),
                participants: participants.clone(),
                sender_name: m.sender_name.clone(),
                sender_handle: if m.from_me { self.account.self_handle.clone() } else { m.sender.clone() },
                sent_at: m.date,
                subject: None,
                body: m.text.clone(),
                outbound: m.from_me,
                read: m.read,
                attachments: m.attachments.clone(),
                html: None,
            })
            .collect();
        ctx.try_deliver_batch(&batch)
    }

    fn register_avatars(&self, names: &Arc<ContactBook>, chats: &[Chat]) {
        let mut todo: Vec<(String, String)> = Vec::new();
        {
            let mut st = self.state.lock();
            if !st.avatar_book.as_ref().is_some_and(|b| Arc::ptr_eq(b, names)) {
                st.avatar_book = Some(names.clone());
                st.avatar_done.clear();
            }
            for chat in chats {
                for h in &chat.participants {
                    if st.avatar_done.insert(h.clone()) {
                        todo.push((h.clone(), h.clone()));
                    }
                }
                if let [only] = chat.participants.as_slice()
                    && st.avatar_done.insert(chat.guid.clone())
                {
                    todo.push((chat.guid.clone(), only.clone()));
                }
            }
        }
        for (key, handle) in todo {
            if let Some(d) = names.photo(&handle) {
                self.avatars.register_image(&key, d.to_vec());
            }
        }
    }

    fn apply_unread(&self, ctx: &Context, chats: &[Chat]) {
        let read: Vec<String> = {
            let mut st = self.state.lock();
            chats
                .iter()
                .filter(|c| st.unread.insert(c.guid.clone(), c.unread) != Some(c.unread) && c.unread == 0)
                .map(|c| c.guid.clone())
                .collect()
        };
        let mut changed = false;
        for guid in read {
            if ctx.store.mark_read(&Store::identifier(&[&ctx.account_id, &guid]), true).is_ok() {
                changed = true;
            }
        }
        if changed {
            ctx.poke();
        }
    }

    /// Applies edits and unsends among the newest rows: an edited message takes
    /// its new text, an unsent one is removed. Each change applies once.
    fn apply_changes(&self, ctx: &Context, db: &Connection, sql: &str, top: i64) {
        let names = self.reader.contacts();
        let Ok(changes) = Reader::changes_in(db, sql, &names, top.saturating_sub(CHANGE_WINDOW)) else { return };
        let fresh: Vec<super::Change> = {
            let mut st = self.state.lock();
            let live: HashSet<&str> = changes.iter().map(|c| c.guid.as_str()).collect();
            st.changes.retain(|g, _| live.contains(g.as_str()));
            changes.iter().filter(|c| st.changes.insert(c.guid.clone(), c.stamp) != Some(c.stamp)).cloned().collect()
        };
        for change in fresh {
            match &change.body {
                Some(body) => ctx.amend(&change.guid, body),
                None => ctx.redact(&change.guid),
            }
        }
    }

    fn apply_receipts(&self, ctx: &Context, db: &Connection) {
        let since = birdsong_core::now_millis() - RECEIPT_WINDOW_MS;
        let Ok(rows) = Reader::receipts_in(db, since) else { return };
        let fresh: Vec<(String, i64, i64)> = {
            let mut st = self.state.lock();
            let live: HashSet<&str> = rows.iter().map(|(g, _, _)| g.as_str()).collect();
            st.receipts.retain(|g, _| live.contains(g.as_str()));
            rows.iter()
                .filter(|(guid, d, r)| st.receipts.insert(guid.clone(), (*d, *r)) != Some((*d, *r)))
                .cloned()
                .collect()
        };
        ctx.receipts(&fresh);
    }

    fn apply_tapbacks(&self, ctx: &Context, db: &Connection, chats: &[Chat], top: i64) {
        let (hw, tracking, fresh): (i64, bool, Vec<String>) = {
            let st = self.state.lock();
            let fresh = chats.iter().filter(|c| !st.tapback_chats.contains(&c.guid)).map(|c| c.guid.clone()).collect();
            (st.tapback_hw, !st.tapback_chats.is_empty(), fresh)
        };
        if hw < top && !tracking {
            self.state.lock().tapback_hw = top;
        } else if hw < top
            && let Ok(events) = Reader::tapbacks_between(db, hw, top)
        {
            let mut by_chat: BTreeMap<String, Vec<super::Tapback>> = BTreeMap::new();
            {
                let st = self.state.lock();
                for (chat, e) in events {
                    if st.tapback_chats.contains(&chat) {
                        by_chat.entry(chat).or_default().push(e);
                    }
                }
            }
            for (chat, events) in by_chat {
                self.apply_tapback_events(ctx, &chat, &events);
            }
            self.state.lock().tapback_hw = top;
        }
        for guid in fresh {
            if let Ok(events) = Reader::tapbacks_in(db, &guid, 0, top) {
                self.apply_tapback_events(ctx, &guid, &events);
                self.state.lock().tapback_chats.insert(guid);
            }
        }
    }

    fn apply_tapback_events(&self, ctx: &Context, chat_guid: &str, events: &[super::Tapback]) {
        if events.is_empty() {
            return;
        }
        let mut updates: Vec<(String, Vec<String>)> = Vec::new();
        {
            let mut st = self.state.lock();
            let state = st.reactions.entry(chat_guid.to_string()).or_default();
            let mut touched: HashSet<String> = HashSet::new();
            for e in events {
                let slot = format!("{}#{}", e.actor, e.kind.rem_euclid(1000));
                match tapback_emoji(e.kind, &e.emoji).filter(|_| e.kind < 3000) {
                    Some(emoji) => {
                        state.entry(e.target.clone()).or_default().insert(slot, emoji);
                    }
                    None => {
                        if let Some(slots) = state.get_mut(&e.target) {
                            slots.remove(&slot);
                        }
                    }
                }
                touched.insert(e.target.clone());
            }
            for target in touched {
                let emojis = state.get(&target).map(|s| s.values().cloned().collect()).unwrap_or_default();
                updates.push((target, emojis));
            }
        }
        for (target, emojis) in updates {
            ctx.react(&target, &emojis);
        }
    }
}

type FileWatcher = notify::KqueueWatcher;

struct Watch {
    watcher: FileWatcher,
    files: Vec<PathBuf>,
    rx: UnboundedReceiver<()>,
}

impl Watch {
    fn rearm(&mut self) {
        for f in &self.files {
            let _ = self.watcher.watch(f, RecursiveMode::NonRecursive);
        }
    }
}

fn watch(db: &Path) -> Option<Watch> {
    let dir = db.parent()?.to_path_buf();
    let base = db.file_name()?.to_string_lossy().into_owned();
    let wal = format!("{base}-wal");
    let names: HashSet<String> = [base.clone(), wal.clone()].into_iter().collect();
    let (tx, rx) = unbounded_channel();
    let watcher = FileWatcher::new(
        move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let relevant = event
                .paths
                .iter()
                .any(|p: &PathBuf| p.file_name().is_some_and(|n| names.contains(n.to_string_lossy().as_ref())));
            if relevant {
                let _ = tx.send(());
            }
        },
        notify::Config::default(),
    )
    .ok()?;
    let mut w = Watch { watcher, files: vec![db.to_path_buf(), dir.join(wal)], rx };
    w.watcher.watch(db, RecursiveMode::NonRecursive).ok()?;
    w.rearm();
    Some(w)
}

#[async_trait]
impl Connector for IMessageConnector {
    fn account(&self) -> &Account {
        &self.inner.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.status(ConnectorState::Connecting, None);
        let mut watcher = watch(self.inner.reader.path());
        self.sync_once(&ctx, FIRST_PASS).await?;
        ctx.status(ConnectorState::Live, None);
        let mut healthy = true;
        loop {
            let wait = if watcher.is_some() { SAFETY_POLL } else { self.poll_interval };
            let woke_by_fs = match watcher.as_mut() {
                Some(w) => tokio::select! {
                    got = w.rx.recv() => Some(got.is_some()),
                    _ = self.kick.notified() => None,
                    _ = tokio::time::sleep(wait) => None,
                },
                None => tokio::select! {
                    _ = self.kick.notified() => None,
                    _ = tokio::time::sleep(wait) => None,
                },
            };
            match woke_by_fs {
                Some(false) => watcher = None,
                Some(true) => {
                    tokio::time::sleep(DEBOUNCE).await;
                    if let Some(w) = watcher.as_mut() {
                        while w.rx.try_recv().is_ok() {}
                        w.rearm();
                    }
                }
                None => {
                    if let Some(w) = watcher.as_mut() {
                        w.rearm();
                    }
                }
            }
            match self.sync_once(&ctx, LIVE_PASS).await {
                Ok(_) if !healthy => {
                    healthy = true;
                    ctx.status(ConnectorState::Live, None);
                }
                Ok(_) => {}
                Err(e) => {
                    healthy = false;
                    ctx.status(ConnectorState::Error, Some(format!("{e:#}")));
                }
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        if !self.allow_send {
            anyhow::bail!("sending is disabled for this connector");
        }
        super::send_imessage(body, &conversation.external_id).await?;
        let kick = self.kick.clone();
        tokio::spawn(async move {
            for ms in [300u64, 1000, 2500] {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                kick.notify_one();
            }
        });
        Ok(())
    }

    async fn send_file(&self, conversation: &Conversation, path: &Path, caption: Option<&str>) -> anyhow::Result<()> {
        if !self.allow_send {
            anyhow::bail!("sending is disabled for this connector");
        }
        let started = birdsong_core::now_millis();
        super::send::send_imessage_file(path, &conversation.external_id).await?;
        self.confirm_attached(&conversation.external_id, started).await?;
        if let Some(c) = caption.filter(|c| !c.is_empty()) {
            super::send_imessage(c, &conversation.external_id).await?;
        }
        self.kick.notify_one();
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

