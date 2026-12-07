use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{
    AccountKind, AccountStatus, Conversation, ConnectorState, Engine, EngineEvent, FeedFilter, FeedItem, FeedQuery,
    Message, OutboxItem, OutboxStatus, SearchHit, Store, now_millis,
};
use gpui_kit::{AsyncApp, Context, EventEmitter, WeakEntity};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::sources::SourceInfo;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Inbox,
    Assistant,
    Calendar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Inbox,
    Chats,
    Mail,
}

#[derive(Clone, Debug)]
pub enum ModelEvent {
    SelectionChanged { auto: bool },
    Reselected,
    ReplyStarted,
    Toast(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PendingState {
    Sending,
    Sent,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingSend {
    pub id: u64,
    pub conversation_id: String,
    pub body: String,
    pub files: Vec<std::path::PathBuf>,
    pub started: i64,
    pub state: PendingState,
    reply: Option<String>,
}

const PENDING_ECHO_SLACK: i64 = 5_000;
const PENDING_LINGER: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq)]
pub struct Swipe {
    pub id: String,
    pub start: f32,
    pub dx: f32,
}

#[derive(Default)]
struct Snapshot {
    items: Vec<FeedItem>,
    companion: Option<(String, i64)>,
    inbox_count: usize,
    chats_unread: usize,
    mail_unread: usize,
    unread_total: i64,
}

pub struct Model {
    pub engine: Arc<Engine>,
    pub store: Arc<Store>,
    pub mode: Mode,
    pub tab: Tab,
    pub filter: FeedFilter,
    pub account_filter: Option<String>,
    pub items: Vec<FeedItem>,
    pub inbox_count: usize,
    pub chats_unread: usize,
    pub mail_unread: usize,
    pub unread_total: i64,
    pub selected: Option<String>,
    pub thread: Option<(Conversation, Vec<Message>)>,
    pub search: String,
    pub hits: Vec<SearchHit>,
    pub statuses: Vec<AccountStatus>,
    pub outbox: Vec<OutboxItem>,
    pub sidebar_hidden: bool,
    pub outbox_open: bool,
    pub error: Option<String>,
    pub reply_to: Option<Message>,
    pub attachments: Vec<std::path::PathBuf>,
    pub pending: Vec<PendingSend>,
    pub companion: Option<(String, i64)>,
    echoes: Vec<String>,
    pending_seq: u64,
    pub swipe: Option<Swipe>,
    pub assistant: gpui_kit::Entity<crate::assistant::Assistant>,
    reload_gen: u64,
    engine_reload: EngineReload,
    selection_gen: u64,
    search_gen: u64,
    loaded: bool,
}

impl EventEmitter<ModelEvent> for Model {}

/// Pending sends in `conversation_id` whose real message has shown up in
/// `msgs`, paired with that message's id. Each outbound message accounts for one
/// pending send, oldest first, and messages in `taken` already cleared an
/// earlier send; failed sends never match, since nothing was delivered for them.
fn echoed(pending: &[PendingSend], conversation_id: &str, msgs: &[Message], taken: &[String]) -> Vec<(u64, String)> {
    let mut claimed: Vec<&str> = taken.iter().map(String::as_str).collect();
    let mut arrived = Vec::new();
    for p in pending.iter().filter(|p| p.conversation_id == conversation_id && !matches!(p.state, PendingState::Failed(_))) {
        let echo = msgs
            .iter()
            .filter(|m| m.outbound && m.sent_at >= p.started - PENDING_ECHO_SLACK)
            .find(|m| !claimed.contains(&m.id.as_str()));
        if let Some(m) = echo {
            claimed.push(&m.id);
            arrived.push((p.id, m.id.clone()));
        }
    }
    arrived
}

pub const SWIPE_TRIGGER: f32 = 56.;
pub const SWIPE_MAX: f32 = 72.;

pub fn needs_you(item: &FeedItem, now: i64) -> bool {
    let c = &item.conversation;
    if item.last_outbound || c.archived || c.muted {
        return false;
    }
    if c.kind == AccountKind::Email {
        return c.unread_count > 0;
    }
    c.last_activity > now - 14 * 86_400_000
}

impl Model {
    pub fn new(engine: Arc<Engine>, events: UnboundedReceiver<EngineEvent>, cx: &mut Context<Self>) -> Self {
        let store = engine.store.clone();
        let assistant = {
            let (engine, weak) = (engine.clone(), cx.weak_entity());
            gpui_kit::AppContext::new(cx, |_| crate::assistant::Assistant::new(engine, weak))
        };
        cx.spawn(async move |this, cx| pump(this, events, cx).await).detach();
        let mut m = Self {
            statuses: crate::companion::statuses(&engine),
            engine,
            store,
            mode: Mode::Inbox,
            tab: Tab::Inbox,
            filter: FeedFilter::All,
            account_filter: None,
            items: vec![],
            inbox_count: 0,
            chats_unread: 0,
            mail_unread: 0,
            unread_total: 0,
            selected: None,
            thread: None,
            search: String::new(),
            hits: vec![],
            outbox: vec![],
            sidebar_hidden: false,
            outbox_open: false,
            error: None,
            assistant,
            reply_to: None,
            attachments: Vec::new(),
            pending: Vec::new(),
            companion: None,
            echoes: Vec::new(),
            pending_seq: 0,
            swipe: None,
            reload_gen: 0,
            engine_reload: EngineReload::Idle,
            selection_gen: 0,
            search_gen: 0,
            loaded: false,
        };
        m.reload(cx);
        m.load_outbox(cx);
        m
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.engine_reload = EngineReload::Idle;
        self.start_reload(true, false, cx);
    }

    fn reload_for_engine(&mut self, thread: bool, cx: &mut Context<Self>) {
        match self.engine_reload {
            EngineReload::Idle => self.start_reload(thread, true, cx),
            EngineReload::Running { queued } => {
                self.engine_reload = EngineReload::Running { queued: Some(queued.unwrap_or(false) || thread) };
            }
        }
    }

    fn start_reload(&mut self, thread: bool, from_engine: bool, cx: &mut Context<Self>) {
        if from_engine {
            self.engine_reload = EngineReload::Running { queued: None };
        }
        self.reload_gen += 1;
        let generation = self.reload_gen;
        let store = self.store.clone();
        let (filter, account, tab, selected) = (self.filter, self.account_filter.clone(), self.tab, self.selected.clone());
        let task = cx.background_executor().spawn(async move { compute(&store, filter, account, tab, selected) });
        cx.spawn(async move |this, cx| {
            let snap = task.await;
            let _ = this.update(cx, |m, cx| {
                if m.reload_gen != generation {
                    return;
                }
                match snap {
                    Ok(s) => m.apply(s, thread, cx),
                    Err(e) => m.error = Some(e.to_string()),
                }
                cx.notify();
                if from_engine
                    && let EngineReload::Running { queued } = std::mem::replace(&mut m.engine_reload, EngineReload::Idle)
                    && let Some(thread) = queued
                {
                    m.start_reload(thread, true, cx);
                }
            });
        })
        .detach();
    }

    fn apply(&mut self, s: Snapshot, thread: bool, cx: &mut Context<Self>) {
        let first_load = !self.loaded;
        self.loaded = true;
        if self.items != s.items {
            self.items = s.items;
        }
        self.inbox_count = s.inbox_count;
        self.chats_unread = s.chats_unread;
        self.mail_unread = s.mail_unread;
        self.unread_total = s.unread_total;
        self.companion = s.companion;
        if first_load && self.selected.is_none()
            && let Some(id) = self.items.first().map(|i| i.conversation.id.clone())
        {
            self.select_with(&id, true, cx);
        } else if self.selected.is_some() && (thread || self.thread.is_none()) {
            self.load_selection(cx);
        }
    }

    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        self.select_with(id, false, cx);
    }

    fn select_with(&mut self, id: &str, auto: bool, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(id) && self.thread.is_some() {
            if !auto {
                cx.emit(ModelEvent::Reselected);
            }
            return;
        }
        self.selected = Some(id.to_string());
        self.reply_to = None;
        self.attachments.clear();
        self.thread = self.thread.take().filter(|(c, _)| c.id == id);
        self.load_selection(cx);
        cx.emit(ModelEvent::SelectionChanged { auto });
        cx.notify();
    }

    fn load_selection(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            self.thread = None;
            return;
        };
        self.selection_gen += 1;
        let generation = self.selection_gen;
        let store = self.store.clone();
        let task = cx.background_executor().spawn(async move { store.conversation(&id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |m, cx| {
                if m.selection_gen != generation {
                    return;
                }
                let next = result.ok().flatten();
                if m.thread != next {
                    m.thread = next;
                    cx.notify();
                }
                if m.reconcile_pending() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn select_adjacent(&mut self, offset: isize, cx: &mut Context<Self>) {
        let ids: Vec<&str> = if self.is_searching() {
            self.hits.iter().map(|h| h.message.conversation_id.as_str()).collect()
        } else {
            self.items.iter().map(|i| i.conversation.id.as_str()).collect()
        };
        if ids.is_empty() {
            return;
        }
        let current = self.selected.as_deref().and_then(|s| ids.iter().position(|i| *i == s));
        let next = match current {
            Some(i) => (i as isize + offset).clamp(0, ids.len() as isize - 1) as usize,
            None => 0,
        };
        if let Some(id) = ids.get(next).map(|s| s.to_string()) {
            self.select(&id, cx);
        }
    }

    pub fn is_searching(&self) -> bool {
        !self.search.trim().is_empty()
    }

    pub fn set_search(&mut self, text: String, cx: &mut Context<Self>) {
        if self.search == text {
            return;
        }
        self.search = text;
        self.search_gen += 1;
        let generation = self.search_gen;
        if !self.is_searching() {
            self.hits.clear();
            cx.notify();
            return;
        }
        let store = self.store.clone();
        let query = self.search.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(60)).await;
            if this.read_with(cx, |m, _| m.search_gen != generation).unwrap_or(true) {
                return;
            }
            let hits = cx.background_executor().spawn(async move { store.search(&query, 80) }).await;
            let _ = this.update(cx, |m, cx| {
                if m.search_gen == generation {
                    m.hits = hits.unwrap_or_default();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.mode = Mode::Inbox;
        self.tab = tab;
        self.account_filter = None;
        self.reload(cx);
        cx.notify();
    }

    pub fn set_filter(&mut self, filter: FeedFilter, cx: &mut Context<Self>) {
        self.mode = Mode::Inbox;
        self.filter = filter;
        self.reload(cx);
        cx.notify();
    }

    pub fn set_account_filter(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.mode = Mode::Inbox;
        self.account_filter = id;
        self.reload(cx);
        cx.notify();
    }

    pub fn selected_conversation(&self) -> Option<&Conversation> {
        self.thread.as_ref().map(|(c, _)| c)
    }

    /// Run a store write (and the receipt it may send) off the UI thread. The
    /// engine emits `Changed` when it is done, which reloads the view.
    fn off_ui(&self, work: impl FnOnce(&Engine) + Send + 'static) {
        let engine = self.engine.clone();
        self.engine.runtime().spawn_blocking(move || work(&engine));
    }

    pub fn toggle_read(&mut self, _cx: &mut Context<Self>) {
        let Some(c) = self.selected_conversation() else { return };
        let (id, read) = (c.id.clone(), c.unread_count > 0);
        self.off_ui(move |e| e.mark_read(&id, read));
    }

    pub fn mark_read_if_needed(&mut self) {
        if let Some(c) = self.selected_conversation()
            && c.unread_count > 0
        {
            let id = c.id.clone();
            self.off_ui(move |e| e.mark_read(&id, true));
        }
    }

    pub fn toggle_archived(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.selected_conversation() else { return };
        let (id, archived) = (c.id.clone(), !c.archived);
        if archived {
            let pos = self.items.iter().position(|i| i.conversation.id == id);
            if let Some(next) = pos.and_then(|p| self.items.get(p + 1).or_else(|| p.checked_sub(1).and_then(|q| self.items.get(q)))) {
                let next = next.conversation.id.clone();
                self.select_with(&next, true, cx);
            }
        }
        self.off_ui(move |e| e.set_archived(&id, archived));
        cx.emit(ModelEvent::Toast(if archived { "Archived".into() } else { "Moved to Inbox".into() }));
    }

    pub fn toggle_muted(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.selected_conversation() else { return };
        let (id, muted) = (c.id.clone(), !c.muted);
        self.off_ui(move |e| e.set_muted(&id, muted));
        cx.emit(ModelEvent::Toast(if muted { "Muted".into() } else { "Unmuted".into() }));
    }

    pub fn start_reply(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let Some((_, msgs)) = self.thread.as_ref() else { return };
        let Some(m) = msgs.iter().find(|m| m.id == message_id) else { return };
        self.reply_to = Some(m.clone());
        cx.emit(ModelEvent::ReplyStarted);
        cx.notify();
    }

    pub fn cancel_reply(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.reply_to.take().is_some();
        if had {
            cx.notify();
        }
        had
    }

    pub fn reply_threads(&self) -> bool {
        self.reply_to.as_ref().is_some_and(|m| self.engine.threads_replies(&m.account_id))
    }

    pub fn swipe_to(&mut self, id: &str, x: f32, cx: &mut Context<Self>) {
        match &mut self.swipe {
            Some(s) if s.id == id => {
                let dx = (x - s.start).clamp(-SWIPE_MAX, SWIPE_MAX);
                if (dx - s.dx).abs() >= 0.5 {
                    s.dx = dx;
                    cx.notify();
                }
            }
            _ => self.swipe = Some(Swipe { id: id.to_string(), start: x, dx: 0. }),
        }
    }

    pub fn swipe_by(&mut self, id: &str, delta: f32, start: bool, cx: &mut Context<Self>) {
        match &mut self.swipe {
            Some(s) if s.id == id => {
                s.dx = (s.dx + delta).clamp(-SWIPE_MAX, SWIPE_MAX);
                cx.notify();
            }
            _ if start => self.swipe = Some(Swipe { id: id.to_string(), start: 0., dx: delta }),
            _ => {}
        }
    }

    pub fn end_swipe(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.swipe.take() else { return };
        if s.dx.abs() >= SWIPE_TRIGGER {
            self.start_reply(&s.id, cx);
        }
        cx.notify();
    }

    pub fn attach(&mut self, paths: impl IntoIterator<Item = std::path::PathBuf>, cx: &mut Context<Self>) {
        if self.selected_conversation().is_none() {
            return;
        }
        for p in paths {
            if p.is_file() && !self.attachments.contains(&p) {
                self.attachments.push(p);
            }
        }
        cx.emit(ModelEvent::ReplyStarted);
        cx.notify();
    }

    pub fn detach(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
            cx.notify();
        }
    }

    pub fn react(&mut self, message_id: &str, emoji: &str, cx: &mut Context<Self>) {
        let (id, emoji) = (message_id.to_string(), emoji.to_string());
        let engine = self.engine.clone();
        let rt = engine.runtime().clone();
        let task = cx.background_executor().spawn(async move { rt.spawn(async move { engine.react(&id, &emoji).await }).await });
        self.report(task, "Couldn't react", cx);
    }

    pub fn send_attachments(&mut self, caption: String, cx: &mut Context<Self>) {
        let Some(c) = self.selected_conversation() else { return };
        let id = c.id.clone();
        let files = std::mem::take(&mut self.attachments);
        self.reply_to = None;
        self.enqueue(id, caption, files, None, cx);
    }

    pub fn send(&mut self, body: String, cx: &mut Context<Self>) {
        let Some(c) = self.selected_conversation() else { return };
        let id = c.id.clone();
        let reply = self.reply_to.take().filter(|m| m.conversation_id == id).map(|m| m.id);
        self.enqueue(id, body, Vec::new(), reply, cx);
    }

    fn enqueue(&mut self, conversation_id: String, body: String, files: Vec<std::path::PathBuf>, reply: Option<String>, cx: &mut Context<Self>) {
        self.pending_seq += 1;
        let id = self.pending_seq;
        self.pending.push(PendingSend {
            id,
            conversation_id,
            body,
            files,
            started: birdsong_core::now_millis(),
            state: PendingState::Sending,
            reply,
        });
        self.dispatch_pending(id, cx);
        // The thread list only re-syncs on a notify; without it the bubble
        // would not appear until the send had already finished.
        cx.notify();
    }

    pub fn pending_for<'a>(&'a self, conversation_id: &'a str) -> impl Iterator<Item = &'a PendingSend> {
        self.pending.iter().filter(move |p| p.conversation_id == conversation_id)
    }

    pub fn retry_pending(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(p) = self.pending.iter_mut().find(|p| p.id == id) else { return };
        if !matches!(p.state, PendingState::Failed(_)) {
            return;
        }
        p.state = PendingState::Sending;
        p.started = birdsong_core::now_millis();
        self.error = None;
        self.dispatch_pending(id, cx);
        cx.notify();
    }

    pub fn discard_pending(&mut self, id: u64, cx: &mut Context<Self>) {
        self.pending.retain(|p| p.id != id);
        cx.notify();
    }

    fn dispatch_pending(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(p) = self.pending.iter().find(|p| p.id == id).cloned() else { return };
        let engine = self.engine.clone();
        let rt = engine.runtime().clone();
        let task = cx.background_executor().spawn(async move {
            rt.spawn(async move {
                if p.files.is_empty() {
                    engine.send_reply(&p.conversation_id, &p.body, p.reply.as_deref()).await
                } else {
                    let caption = Some(p.body.as_str()).filter(|c| !c.is_empty());
                    engine.send_files(&p.conversation_id, &p.files, caption).await
                }
            })
            .await
        });
        cx.spawn(async move |this, cx| {
            let err = match task.await {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("{e:#}")),
                Err(e) => Some(e.to_string()),
            };
            let sent = err.is_none();
            let _ = this.update(cx, |m, cx| {
                if let Some(p) = m.pending.iter_mut().find(|p| p.id == id) {
                    p.state = match &err {
                        None => PendingState::Sent,
                        Some(e) => PendingState::Failed(e.clone()),
                    };
                }
                if let Some(e) = err {
                    m.error = Some(format!("Couldn't send: {e}"));
                }
                m.reconcile_pending();
                cx.notify();
            });
            if !sent {
                return;
            }
            cx.background_executor().timer(PENDING_LINGER).await;
            let _ = this.update(cx, |m, cx| {
                let before = m.pending.len();
                m.pending.retain(|p| p.id != id || p.state != PendingState::Sent);
                if m.pending.len() != before {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn reconcile_pending(&mut self) -> bool {
        let Some((conv, msgs)) = self.thread.as_ref() else { return false };
        let arrived = echoed(&self.pending, &conv.id, msgs, &self.echoes);
        if arrived.is_empty() {
            return false;
        }
        self.pending.retain(|p| !arrived.iter().any(|(id, _)| *id == p.id));
        self.echoes.extend(arrived.into_iter().map(|(_, m)| m));
        let excess = self.echoes.len().saturating_sub(200);
        self.echoes.drain(..excess);
        true
    }

    fn report(
        &mut self,
        task: gpui_kit::Task<Result<anyhow::Result<()>, tokio::task::JoinError>>,
        what: &'static str,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let err = match task.await {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("{e:#}")),
                Err(e) => Some(e.to_string()),
            };
            let _ = this.update(cx, |m, cx| {
                if let Some(e) = err {
                    m.error = Some(format!("{what}: {e}"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_outbox(&mut self, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let task = cx.background_executor().spawn(async move {
            let _ = store.delete_stale_auto_drafts();
            store.outbox(Some(OutboxStatus::Pending))
        });
        cx.spawn(async move |this, cx| {
            let items = task.await.unwrap_or_default();
            let _ = this.update(cx, |m, cx| {
                if m.outbox != items {
                    m.outbox = items;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn pending_outbox(&self) -> impl Iterator<Item = &OutboxItem> {
        self.outbox.iter().filter(|o| o.status == OutboxStatus::Pending)
    }

    pub fn approve(&mut self, id: String, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let rt = engine.runtime().clone();
        let task = cx.background_executor().spawn(async move { rt.spawn(async move { engine.approve(&id, "user").await }).await });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |m, cx| {
                match r {
                    Ok(Ok(_)) => cx.emit(ModelEvent::Toast("Sent".into())),
                    Ok(Err(e)) => m.error = Some(e.to_string()),
                    Err(e) => m.error = Some(e.to_string()),
                }
                m.load_outbox(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reject(&mut self, id: &str, cx: &mut Context<Self>) {
        let (store, id) = (self.store.clone(), id.to_string());
        self.run_draft_change(cx, move || store.reject_draft(&id, "user"));
    }

    pub fn edit_draft(&mut self, id: &str, body: &str, cx: &mut Context<Self>) {
        let (store, id, body) = (self.store.clone(), id.to_string(), body.to_string());
        self.run_draft_change(cx, move || store.edit_draft(&id, &body, "user"));
    }

    fn run_draft_change(&mut self, cx: &mut Context<Self>, work: impl FnOnce() -> Result<(), birdsong_core::OutboxError> + Send + 'static) {
        let task = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |m, cx| {
                if let Err(e) = result {
                    m.error = Some(e.to_string());
                    cx.notify();
                }
                m.load_outbox(cx);
            });
        })
        .detach();
    }

    pub fn source_info(&self, c: &Conversation) -> SourceInfo {
        let account = self.statuses.iter().find(|s| s.account.id == c.account_id).map(|s| &s.account);
        SourceInfo::of(
            &c.title,
            c.kind,
            account.map_or("", |a| a.label.as_str()),
            account.map_or("#2383E2", |a| a.color_hex.as_str()),
        )
    }

    pub fn participants_line(&self, c: &Conversation) -> String {
        let me = self.statuses.iter().find(|s| s.account.id == c.account_id).map(|s| s.account.self_handle.as_str());
        let others: Vec<&String> = c.participants.iter().filter(|p| Some(p.as_str()) != me).collect();
        if c.kind == AccountKind::Matrix {
            let n = others.len().max(1);
            return if n == 1 { "Direct message".into() } else { format!("{n} participants") };
        }
        let shown: Vec<&str> = others.iter().take(3).map(|s| s.as_str()).collect();
        let joined = shown.join(", ");
        if others.len() > 3 { format!("{joined} +{} more", others.len() - 3) } else { joined }
    }

    pub fn list_heading(&self) -> String {
        if let Some(id) = &self.account_filter
            && let Some(s) = self.statuses.iter().find(|s| &s.account.id == id)
        {
            return s.account.label.clone();
        }
        match self.filter {
            FeedFilter::Archived => return "Archive".into(),
            FeedFilter::Unread => return "Unread".into(),
            FeedFilter::All => {}
        }
        match self.tab {
            Tab::Inbox => "Inbox",
            Tab::Chats => "Chats",
            Tab::Mail => "Mail",
        }
        .into()
    }

    pub fn live_summary(&self) -> (usize, usize) {
        let live = self.statuses.iter().filter(|s| s.state == ConnectorState::Live).count();
        let failing = self.statuses.iter().filter(|s| s.state == ConnectorState::Error).count();
        (live, failing)
    }

    fn on_engine(&mut self, changed: Option<ChangedSet>, cx: &mut Context<Self>) {
        let statuses = crate::companion::statuses(&self.engine);
        if statuses != self.statuses {
            self.statuses = statuses;
            cx.notify();
        }
        if let Some(set) = changed {
            let thread = set.unscoped || self.selected.as_ref().is_some_and(|id| set.ids.contains(id));
            self.reload_for_engine(thread, cx);
            self.load_outbox(cx);
            if self.is_searching() {
                let q = std::mem::take(&mut self.search);
                self.set_search(q, cx);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineReload {
    Idle,
    Running { queued: Option<bool> },
}

struct ChangedSet {
    ids: HashSet<String>,
    unscoped: bool,
}

async fn pump(this: WeakEntity<Model>, mut events: UnboundedReceiver<EngineEvent>, cx: &mut AsyncApp) {
    while let Some(first) = events.recv().await {
        let mut changed = false;
        let mut unscoped = false;
        let mut statuses = Vec::new();
        let mut delivered = Vec::new();
        let mut take = |ev: EngineEvent, changed: &mut bool| match ev {
            EngineEvent::Changed(id) => {
                *changed = true;
                match id {
                    Some(id) => delivered.push(id),
                    None => unscoped = true,
                }
            }
            EngineEvent::Status { account_id, state, detail } => statuses.push((account_id, state, detail)),
        };
        take(first, &mut changed);
        cx.background_executor().timer(Duration::from_millis(120)).await;
        while let Ok(ev) = events.try_recv() {
            take(ev, &mut changed);
        }
        let ok = this.update(cx, |m, cx| {
            for (id, state, detail) in statuses.drain(..) {
                m.engine.apply_status(&id, state, detail);
            }
            let ids = std::mem::take(&mut delivered);
            let set = changed.then(|| ChangedSet { ids: ids.iter().cloned().collect(), unscoped });
            m.on_engine(set, cx);
            crate::agent::delivered(&m.store, ids.clone(), cx);
            crate::notify::delivered(&m.store, ids, cx);
        });
        if ok.is_err() {
            return;
        }
    }
}

fn compute(
    store: &Store,
    filter: FeedFilter,
    account: Option<String>,
    tab: Tab,
    selected: Option<String>,
) -> Result<Snapshot, birdsong_core::StoreError> {
    let now = now_millis();
    let everything = store.feed(&FeedQuery { filter: FeedFilter::All, account_id: None, limit: 600 })?;
    let feed = if filter == FeedFilter::All && account.is_none() {
        everything.clone()
    } else {
        store.feed(&FeedQuery { filter, account_id: account.clone(), limit: 600 })?
    };
    let plain = filter == FeedFilter::All && account.is_none();
    let mut shown: Vec<FeedItem> = match (tab, plain) {
        (Tab::Inbox, true) => {
            let mut v: Vec<FeedItem> = feed.iter().filter(|i| needs_you(i, now)).cloned().collect();
            if let Some(sel) = &selected
                && !v.iter().any(|i| &i.conversation.id == sel)
                && let Some(kept) = feed.iter().find(|i| &i.conversation.id == sel)
            {
                v.push(kept.clone());
                v.sort_by_key(|i| std::cmp::Reverse(i.conversation.last_activity));
            }
            v
        }
        (Tab::Chats, _) => feed.iter().filter(|i| i.conversation.kind != AccountKind::Email).cloned().collect(),
        (Tab::Mail, _) => feed.iter().filter(|i| i.conversation.kind == AccountKind::Email).cloned().collect(),
        (Tab::Inbox, false) => feed,
    };
    shown.truncate(400);
    let companion = store
        .conversation_by_external(crate::companion::ACCOUNT_ID, crate::companion::THREAD)?
        .map(|c| (c.id, c.unread_count));
    Ok(Snapshot {
        companion,
        inbox_count: everything.iter().filter(|i| needs_you(i, now)).count(),
        chats_unread: everything
            .iter()
            .filter(|i| i.conversation.kind != AccountKind::Email && i.conversation.unread_count > 0)
            .count(),
        mail_unread: everything
            .iter()
            .filter(|i| i.conversation.kind == AccountKind::Email && i.conversation.unread_count > 0)
            .count(),
        unread_total: store.counts()?.unread,
        items: shown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(id: u64, conversation: &str, started: i64, state: PendingState) -> PendingSend {
        PendingSend { id, conversation_id: conversation.into(), body: "hi".into(), files: vec![], started, state, reply: None }
    }

    fn message(id: &str, sent_at: i64, outbound: bool) -> Message {
        Message {
            id: id.into(),
            conversation_id: "c".into(),
            account_id: "a".into(),
            external_id: id.into(),
            sender_name: String::new(),
            sender_handle: String::new(),
            sent_at,
            subject: None,
            body: "hi".into(),
            outbound,
            read: true,
            attachments: vec![],
            html: None,
            reactions: vec![],
            receipt: Default::default(),
        }
    }

    #[test]
    fn a_pending_send_stays_until_its_message_arrives() {
        let p = [pending(1, "c", 10_000, PendingState::Sending)];
        assert!(echoed(&p, "c", &[message("old", 1_000, true), message("theirs", 10_500, false)], &[]).is_empty());
        assert_eq!(echoed(&p, "c", &[message("old", 1_000, true), message("new", 10_200, true)], &[]), vec![(1, "new".into())]);
    }

    #[test]
    fn each_arrival_clears_one_pending_send_in_order() {
        let p = [pending(1, "c", 10_000, PendingState::Sent), pending(2, "c", 10_100, PendingState::Sending)];
        assert_eq!(echoed(&p, "c", &[message("m1", 10_050, true)], &[]), vec![(1, "m1".into())]);
        assert_eq!(
            echoed(&p, "c", &[message("m1", 10_050, true), message("m2", 10_150, true)], &[]),
            vec![(1, "m1".into()), (2, "m2".into())]
        );
        let later = [pending(2, "c", 10_100, PendingState::Sending)];
        assert!(echoed(&later, "c", &[message("m1", 10_050, true)], &["m1".into()]).is_empty());
    }

    #[test]
    fn failed_sends_and_other_chats_are_left_alone() {
        let p = [pending(1, "c", 10_000, PendingState::Failed("offline".into())), pending(2, "other", 10_000, PendingState::Sending)];
        assert!(echoed(&p, "c", &[message("m1", 10_050, true)], &[]).is_empty());
    }
}
