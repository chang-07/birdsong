use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope};
use notify::{EventKind, RecursiveMode, Watcher};
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::{Reader, THREAD_TITLE_PREFIX, tapback_emoji};
use crate::avatars::AvatarDirectory;

const FIRST_PASS: i64 = 40;
const LIVE_PASS: i64 = 20;
const DEBOUNCE: Duration = Duration::from_millis(250);
const SAFETY_POLL: Duration = Duration::from_secs(15);
const RECEIPT_WINDOW_MS: i64 = 3 * 24 * 3600 * 1000;

#[derive(Default)]
struct SyncState {
    last_row_id: HashMap<String, i64>,
    last_tapback: HashMap<String, i64>,
    reactions: HashMap<String, HashMap<String, BTreeMap<String, String>>>,
    receipts: HashMap<String, (i64, i64)>,
}

struct Inner {
    account: Account,
    reader: Reader,
    backfill_chats: i64,
    state: Mutex<SyncState>,
    avatars: Arc<AvatarDirectory>,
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
        let mut avatars: Vec<(String, Vec<u8>)> = Vec::new();
        let mut delivered = 0;
        for chat in self.reader.chats(self.backfill_chats)? {
            for h in &chat.participants {
                if let Some(d) = self.reader.photo(h) {
                    avatars.push((h.clone(), d));
                }
            }
            if let [only] = chat.participants.as_slice()
                && let Some(d) = self.reader.photo(only)
            {
                avatars.push((chat.guid.clone(), d));
            }
            let after = self.state.lock().last_row_id.get(&chat.guid).copied().unwrap_or(0);
            let items = self.reader.messages(&chat.guid, per_chat, after)?;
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
            delivered += ctx.deliver_batch(&batch);
            if let Some(last) = items.last() {
                self.state.lock().last_row_id.insert(chat.guid.clone(), after.max(last.row_id));
            }
            self.apply_tapbacks(ctx, &chat.guid);
        }
        for (h, d) in avatars {
            self.avatars.register_image(&h, d);
        }
        self.apply_receipts(ctx);
        Ok(delivered)
    }

    fn apply_receipts(&self, ctx: &Context) {
        let since = birdsong_core::now_millis() - RECEIPT_WINDOW_MS;
        let Ok(rows) = self.reader.receipts(since) else { return };
        let fresh: Vec<(String, i64, i64)> = {
            let mut st = self.state.lock();
            rows.into_iter()
                .filter(|(guid, d, r)| st.receipts.insert(guid.clone(), (*d, *r)) != Some((*d, *r)))
                .collect()
        };
        ctx.receipts(&fresh);
    }

    fn apply_tapbacks(&self, ctx: &Context, chat_guid: &str) {
        let after = self.state.lock().last_tapback.get(chat_guid).copied().unwrap_or(0);
        let Ok(events) = self.reader.tapbacks(chat_guid, after) else { return };
        let Some(last) = events.last().map(|e| e.row_id) else { return };
        let mut updates: Vec<(String, Vec<String>)> = Vec::new();
        {
            let mut st = self.state.lock();
            let state = st.reactions.entry(chat_guid.to_string()).or_default();
            let mut touched: HashSet<String> = HashSet::new();
            for e in &events {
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
            st.last_tapback.insert(chat_guid.to_string(), last);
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
        super::send::send_imessage_file(path, &conversation.external_id).await?;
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

