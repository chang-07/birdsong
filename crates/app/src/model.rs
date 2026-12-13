use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{
    AccountKind, AccountStatus, Conversation, ConnectorState, Engine, EngineEvent, FeedFilter, FeedItem, FeedQuery,
    Message, OutboxItem, OutboxStatus, SearchHit, Store, ThreadPage, now_millis,
};
use gpui_kit::{AsyncApp, Context, EventEmitter, WeakEntity};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::sources::SourceInfo;
use crate::spaces::{Members, Spaces};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Inbox,
    Assistant,
    Calendar,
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

/// Messages loaded when a conversation opens, and per step when the reader
/// scrolls back past them. A long chat holds thousands; one screen shows a few
/// dozen.
pub const THREAD_PAGE: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub struct Swipe {
    pub id: String,
    pub start: f32,
    pub dx: f32,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    items: Vec<FeedItem>,
    companion: Option<(String, i64)>,
    badges: Vec<(String, usize)>,
    unread_total: i64,
}

pub struct Model {
    pub engine: Arc<Engine>,
    pub store: Arc<Store>,
    pub mode: Mode,
    pub spaces: Spaces,
    pub filter: FeedFilter,
    pub account_filter: Option<String>,
    pub items: Vec<FeedItem>,
    pub badges: Vec<(String, usize)>,
    pub unread_total: i64,
    pub selected: Option<String>,
    /// The open conversation and the newest of its messages, oldest first. Older
    /// ones load a page at a time as the reader scrolls up (`load_older`).
    pub thread: Option<(Conversation, Vec<Message>)>,
    /// How many messages the open conversation holds, loaded or not.
    pub thread_total: usize,
    older_gen: u64,
    older_loading: bool,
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
    /// The last full feed scan, and when it was read: engine reloads that touched
    /// only a few conversations re-read just those rows into it.
    scan: Option<(Arc<Vec<FeedItem>>, std::time::Instant)>,
    /// Conversations the engine changed since the last reload started; `None` when
    /// something changed that no id covers.
    dirty: Option<HashSet<String>>,
    selection_gen: u64,
    search_gen: u64,
    loaded: bool,
    space_selection: std::collections::HashMap<String, String>,
    reselect: bool,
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
            spaces: crate::spaces::load(),
            filter: FeedFilter::All,
            account_filter: None,
            items: vec![],
            badges: vec![],
            unread_total: 0,
            selected: None,
            thread: None,
            thread_total: 0,
            older_gen: 0,
            older_loading: false,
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
            scan: None,
            dirty: Some(HashSet::new()),
            selection_gen: 0,
            search_gen: 0,
            loaded: false,
            space_selection: std::collections::HashMap::new(),
            reselect: false,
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
        let dirty = self.dirty.replace(HashSet::new());
        let base = match (from_engine, dirty, &self.scan) {
            (true, Some(ids), Some((scan, at))) if ids.len() <= INCREMENTAL_MAX && at.elapsed() < FULL_SCAN_EVERY => {
                Some((scan.clone(), ids))
            }
            _ => {
                // Until this full scan lands, a scan from before it can't be patched.
                self.scan = None;
                None
            }
        };
        let full = base.is_none();
        let store = self.store.clone();
        let (filter, account, spaces, selected) = (self.filter, self.account_filter.clone(), self.spaces.clone(), self.selected.clone());
        // When the open thread needs reloading too, read it in the same task so the
        // feed and the thread land in one update and one redraw, not two.
        let page_for = thread.then(|| self.thread_request()).flatten();
        let selection_gen = self.selection_gen;
        let task = cx.background_executor().spawn(async move {
            let snap = compute_with(&store, filter, account, &spaces, selected, base.as_ref().map(|(s, ids)| (s.as_slice(), ids)));
            let page = page_for.map(|(id, from)| {
                let page = store.conversation_window(&id, from.as_deref(), THREAD_PAGE);
                Prefetched { id, page, selection_gen }
            });
            (snap, page)
        });
        cx.spawn(async move |this, cx| {
            let (snap, page) = task.await;
            let _ = this.update(cx, |m, cx| {
                if m.reload_gen != generation {
                    return;
                }
                let changed = match snap {
                    Ok((s, scan)) => {
                        if full {
                            m.scan = Some((scan, std::time::Instant::now()));
                        } else if let Some((_, at)) = m.scan.take() {
                            m.scan = Some((scan, at));
                        }
                        m.apply(s, thread, page, cx)
                    }
                    Err(e) => {
                        m.error = Some(e.to_string());
                        true
                    }
                };
                // Most engine events touch nothing on screen; redraw only when the
                // snapshot or the prefetched thread differs (separate thread loads
                // notify for themselves).
                if changed {
                    cx.notify();
                }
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

    /// Take a fresh feed snapshot; whether anything it shows changed.
    fn apply(&mut self, s: Snapshot, thread: bool, page: Option<Prefetched>, cx: &mut Context<Self>) -> bool {
        let first_load = !self.loaded;
        self.loaded = true;
        let fresh_items = self.items != s.items;
        let changed = first_load
            || fresh_items
            || self.badges != s.badges
            || self.unread_total != s.unread_total
            || self.companion != s.companion;
        if fresh_items {
            self.items = s.items;
        }
        self.badges = s.badges;
        self.unread_total = s.unread_total;
        self.companion = s.companion;
        if std::mem::take(&mut self.reselect) {
            let keep = self.selected.take().filter(|id| self.items.iter().any(|i| &i.conversation.id == id));
            match keep.or_else(|| self.items.first().map(|i| i.conversation.id.clone())) {
                Some(id) => self.select_with(&id, true, cx),
                None => {
                    self.selected = None;
                    self.thread = None;
                    cx.emit(ModelEvent::SelectionChanged { auto: true });
                    return true;
                }
            }
        } else if first_load && self.selected.is_none()
            && let Some(id) = self.items.first().map(|i| i.conversation.id.clone())
        {
            self.select_with(&id, true, cx);
        } else if self.selected.is_some() && (thread || self.thread.is_none()) {
            match page {
                // Read for this selection, with nothing selected or loaded since.
                Some(Prefetched { id, page: Ok(page), selection_gen })
                    if selection_gen == self.selection_gen && self.selected.as_deref() == Some(id.as_str()) =>
                {
                    return self.set_thread(page) || changed;
                }
                _ => self.load_selection(cx),
            }
        }
        changed
    }

    /// The open conversation's id, and the oldest message shown so a reload keeps
    /// the pages already scrolled into.
    fn thread_request(&self) -> Option<(String, Option<String>)> {
        let id = self.selected.clone()?;
        let from = self.thread.as_ref().filter(|(c, _)| c.id == id).and_then(|(_, msgs)| msgs.first()).map(|m| m.id.clone());
        Some((id, from))
    }

    /// Show a freshly read page of the open thread; whether anything on screen changed.
    /// Bumps the selection generation so an older load still in flight is dropped.
    fn set_thread(&mut self, page: Option<ThreadPage>) -> bool {
        self.selection_gen += 1;
        self.thread_total = page.as_ref().map_or(0, |p| p.total);
        let next = page.map(|p| with_older(self.thread.as_ref(), p));
        let mut changed = false;
        if self.thread != next {
            self.thread = next;
            changed = true;
        }
        self.reconcile_pending() || changed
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
        self.forget_older();
        self.load_selection(cx);
        cx.emit(ModelEvent::SelectionChanged { auto });
        cx.notify();
    }

    /// Drop any in-flight page of older messages, for when the thread it was
    /// meant for is going away.
    fn forget_older(&mut self) {
        self.older_gen += 1;
        self.older_loading = false;
    }

    /// (Re)load the open conversation: everything from the oldest message already
    /// shown on, or its newest page when nothing is shown yet. Reloads for engine
    /// events read a few hundred rows, however long the chat.
    fn load_selection(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            self.thread = None;
            self.thread_total = 0;
            return;
        };
        self.selection_gen += 1;
        let generation = self.selection_gen;
        let store = self.store.clone();
        let from = self.thread_request().and_then(|(_, from)| from);
        let task = cx.background_executor().spawn(async move { store.conversation_window(&id, from.as_deref(), THREAD_PAGE) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |m, cx| {
                if m.selection_gen != generation {
                    return;
                }
                if m.set_thread(result.ok().flatten()) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Whether the open conversation has messages older than those loaded.
    pub fn has_older(&self) -> bool {
        self.thread.as_ref().is_some_and(|(_, msgs)| self.thread_total > msgs.len())
    }

    /// Load the page of messages just before the oldest one shown, and put it in
    /// front of the thread. Does nothing while a page is already on its way.
    pub fn load_older(&mut self, cx: &mut Context<Self>) {
        if self.older_loading || !self.has_older() {
            return;
        }
        let Some((conv, Some(first))) = self.thread.as_ref().map(|(c, msgs)| (c.id.clone(), msgs.first().map(|m| m.id.clone()))) else {
            return;
        };
        self.older_gen += 1;
        self.older_loading = true;
        let generation = self.older_gen;
        let store = self.store.clone();
        let (id, before) = (conv.clone(), first.clone());
        let task = cx.background_executor().spawn(async move { store.messages_before(&id, &before, THREAD_PAGE) });
        cx.spawn(async move |this, cx| {
            let older = task.await;
            let _ = this.update(cx, |m, cx| {
                if m.older_gen != generation {
                    return;
                }
                m.older_loading = false;
                let Some((c, msgs)) = m.thread.as_mut() else { return };
                // A reload may have replaced the thread meanwhile; the page only
                // fits in front of the message it was fetched against.
                if c.id != conv || msgs.first().map(|x| &x.id) != Some(&first) {
                    return;
                }
                match older {
                    Ok(older) if !older.is_empty() => {
                        msgs.splice(0..0, older);
                    }
                    // Nothing older after all (deleted meanwhile): stop asking.
                    Ok(_) => m.thread_total = msgs.len(),
                    Err(e) => m.error = Some(format!("Couldn't load older messages: {e}")),
                }
                cx.notify();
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

    pub fn badge(&self, space_id: &str) -> usize {
        self.badges.iter().find(|(id, _)| id == space_id).map_or(0, |(_, n)| *n)
    }

    pub fn show_space(&mut self, id: &str, cx: &mut Context<Self>) {
        let switching = self.spaces.active_id() != id && self.spaces.get(id).is_some();
        let reset = self.mode != Mode::Inbox || self.filter != FeedFilter::All || self.account_filter.is_some();
        if !switching && !reset {
            return;
        }
        self.mode = Mode::Inbox;
        self.filter = FeedFilter::All;
        self.account_filter = None;
        if switching {
            let previous = self.spaces.active_id().to_string();
            match self.selected.take() {
                Some(sel) => self.space_selection.insert(previous, sel),
                None => self.space_selection.remove(&previous),
            };
            self.spaces.activate(id);
            crate::spaces::save(&self.spaces);
            self.selected = self.space_selection.get(id).cloned();
            self.reselect = true;
        }
        self.reload(cx);
        cx.notify();
    }

    pub fn show_feed(&mut self, cx: &mut Context<Self>) {
        let id = self.spaces.active_id().to_string();
        self.show_space(&id, cx);
    }

    pub fn show_space_at(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.spaces.nth(index).map(str::to_string) {
            self.show_space(&id, cx);
        }
    }

    pub fn step_space(&mut self, offset: isize, cx: &mut Context<Self>) {
        if let Some(id) = self.spaces.step(offset).map(str::to_string) {
            self.show_space(&id, cx);
        }
    }

    pub fn edit_spaces(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Spaces) -> bool) {
        let shape = |s: &Spaces| s.list().iter().map(|x| (x.id.clone(), x.members.clone(), x.needs_you)).collect::<Vec<_>>();
        let (before, old_shape) = (self.spaces.active_id().to_string(), shape(&self.spaces));
        if !f(&mut self.spaces) {
            return;
        }
        crate::spaces::save(&self.spaces);
        self.badges.retain(|(id, _)| self.spaces.get(id).is_some());
        if self.spaces.active_id() != before {
            self.space_selection.remove(&before);
            self.selected = self.space_selection.get(self.spaces.active_id()).cloned();
            self.reselect = true;
        }
        if self.reselect || shape(&self.spaces) != old_shape {
            self.reload(cx);
        }
        cx.notify();
    }

    pub fn account_kinds(&self) -> Vec<(String, AccountKind)> {
        self.statuses.iter().map(|s| (s.account.id.clone(), s.account.kind)).collect()
    }

    pub fn open_conversation(&mut self, id: &str, cx: &mut Context<Self>) {
        let listed = self.items.iter().any(|i| i.conversation.id == id);
        if !listed && let Ok(Some(c)) = self.store.conversation_meta(id) {
            match self.spaces.find_containing(&c.account_id, c.kind).map(str::to_string) {
                Some(target) => self.show_space(&target, cx),
                None => {
                    self.filter = FeedFilter::All;
                    self.account_filter = None;
                }
            }
            self.reselect = false;
        }
        self.mode = Mode::Inbox;
        self.select(id, cx);
        if !listed {
            self.reload(cx);
        }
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
        self.spaces.current().map_or_else(|| "Inbox".into(), |s| s.name.clone())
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
            match (&mut self.dirty, set.unscoped) {
                (Some(dirty), false) => dirty.extend(set.ids.iter().cloned()),
                _ => self.dirty = None,
            }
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

/// A freshly loaded window of a thread, keeping the older messages that were
/// shown in front of it. A reload asked for everything from the oldest message
/// shown at the time; a page of older messages that arrived since then would
/// otherwise vanish again, and the reader's place with it.
pub(crate) fn with_older(current: Option<&(Conversation, Vec<Message>)>, page: ThreadPage) -> (Conversation, Vec<Message>) {
    let ThreadPage { conversation, mut messages, .. } = page;
    if let Some((c, shown)) = current
        && c.id == conversation.id
        && let Some(first) = messages.first()
        && let Some(k) = shown.iter().position(|m| m.id == first.id)
        && let Some(older) = shown.get(..k)
    {
        messages.splice(0..0, older.iter().cloned());
    }
    (conversation, messages)
}

/// A page of the open thread read alongside a feed reload, and the selection it was
/// read for.
struct Prefetched {
    id: String,
    page: Result<Option<ThreadPage>, birdsong_core::StoreError>,
    selection_gen: u64,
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

/// Conversations read for badges and the needs-you view, and the most a list shows.
const FEED_SCAN: usize = 600;
const FEED_SHOWN: usize = 400;

/// Engine reloads patch the last scan only when at most this many conversations
/// changed, and only for this long after a full scan; past either, they read it all.
const INCREMENTAL_MAX: usize = 64;
const FULL_SCAN_EVERY: Duration = Duration::from_secs(30);

#[cfg(test)]
pub(crate) fn compute(
    store: &Store,
    filter: FeedFilter,
    account: Option<String>,
    spaces: &Spaces,
    selected: Option<String>,
) -> Result<Snapshot, birdsong_core::StoreError> {
    compute_with(store, filter, account, spaces, selected, None).map(|(s, _)| s)
}

/// `scan` with the rows of `changed` read again: each changed conversation leaves
/// its old place and, unless it is now archived or gone, goes back where its
/// activity puts it.
fn patch_scan(scan: &[FeedItem], changed: &HashSet<String>, fresh: Vec<FeedItem>) -> Vec<FeedItem> {
    let mut items: Vec<FeedItem> = scan.iter().filter(|i| !changed.contains(&i.conversation.id)).cloned().collect();
    for f in fresh {
        let at = items.partition_point(|i| i.conversation.last_activity >= f.conversation.last_activity);
        items.insert(at, f);
    }
    items.truncate(FEED_SCAN);
    items
}

/// Like [`compute`], and also returns the full scan it read. With `base` (an earlier
/// scan and the conversations changed since), only those rows are read again.
pub(crate) fn compute_with(
    store: &Store,
    filter: FeedFilter,
    account: Option<String>,
    spaces: &Spaces,
    selected: Option<String>,
    base: Option<(&[FeedItem], &HashSet<String>)>,
) -> Result<(Snapshot, Arc<Vec<FeedItem>>), birdsong_core::StoreError> {
    let now = now_millis();
    let (members, needs) = spaces.current().map_or((Members::All, false), |s| (s.members.clone(), s.needs_you));
    let scope = match (&account, &members) {
        (Some(_), _) | (None, Members::All) => None,
        (None, m) => m.resolve(&store.accounts()?.into_iter().map(|a| (a.id, a.kind)).collect::<Vec<_>>()),
    };
    let everything = Arc::new(match base {
        Some((scan, changed)) => {
            let ids: Vec<String> = changed.iter().cloned().collect();
            patch_scan(scan, changed, store.feed_rows(&ids)?)
        }
        None => store.feed(&FeedQuery { filter: FeedFilter::All, account_id: None, account_ids: None, limit: FEED_SCAN as i64 })?,
    });
    let badges = badges(spaces, &everything, now);
    let plain = filter == FeedFilter::All && account.is_none();
    // Only the needs-you view filters after the query and so needs the longer
    // scan; every other view shows the first FEED_SHOWN rows as they come.
    let limit = if needs && plain { FEED_SCAN } else { FEED_SHOWN };
    let feed = if plain && scope.is_none() {
        let take = if needs { FEED_SCAN } else { FEED_SHOWN };
        everything.iter().take(take).cloned().collect()
    } else {
        store.feed(&FeedQuery { filter, account_id: account.clone(), account_ids: scope, limit: limit as i64 })?
    };
    let mut shown: Vec<FeedItem> = if needs && plain {
        // The selected conversation stays listed after it stops needing you, in
        // its place by activity (the feed is already in that order).
        feed.into_iter().filter(|i| needs_you(i, now) || selected.as_ref() == Some(&i.conversation.id)).collect()
    } else {
        feed
    };
    shown.truncate(FEED_SHOWN);
    // Filtering in place keeps the buffer the whole scan was read into.
    shown.shrink_to_fit();
    let companion = store
        .conversation_by_external(crate::companion::ACCOUNT_ID, crate::companion::THREAD)?
        .map(|c| (c.id, c.unread_count));
    Ok((Snapshot { companion, badges, unread_total: store.counts()?.unread, items: shown }, everything))
}

fn badges(spaces: &Spaces, items: &[FeedItem], now: i64) -> Vec<(String, usize)> {
    spaces
        .list()
        .iter()
        .map(|s| {
            let n = items
                .iter()
                .filter(|i| s.members.contains(&i.conversation.account_id, i.conversation.kind))
                .filter(|i| if s.needs_you { needs_you(i, now) } else { i.conversation.unread_count > 0 })
                .count();
            (s.id.clone(), n)
        })
        .collect()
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

    fn seeded_store() -> Store {
        let s = Store::in_memory().unwrap_or_else(|e| unreachable!("{e}"));
        for (id, kind) in [("mail", AccountKind::Email), ("chat", AccountKind::Matrix), ("work", AccountKind::Matrix)] {
            let a = birdsong_core::Account { id: id.into(), kind, label: id.into(), self_handle: "me".into(), color_hex: "#000000".into() };
            assert!(s.upsert_account(&a).is_ok());
        }
        let now = now_millis();
        let incoming = |n: i64, thread: &str, read: bool| birdsong_core::IncomingMessage {
            external_id: format!("{thread}-{n}"),
            thread_key: thread.into(),
            thread_title: thread.into(),
            sender_handle: "them".into(),
            sent_at: now - 30 * 86_400_000 + n,
            body: "hi".into(),
            read,
            ..Default::default()
        };
        let chats: Vec<_> = (0..650).map(|n| incoming(1_000 + n, &format!("chat{n}"), true)).collect();
        assert!(s.ingest_batch("chat", AccountKind::Matrix, &chats).is_ok());
        assert!(s.ingest_batch("mail", AccountKind::Email, &[incoming(1, "old-mail", false)]).is_ok());
        assert!(s.ingest_batch("work", AccountKind::Matrix, &[incoming(2, "work-chat", false)]).is_ok());
        s
    }

    fn shown(s: &Store, spaces: &Spaces) -> Vec<String> {
        let snap = compute(s, FeedFilter::All, None, spaces, None).unwrap_or_else(|e| unreachable!("{e}"));
        snap.items.iter().map(|i| i.conversation.account_id.clone()).collect()
    }

    #[test]
    fn a_patched_scan_matches_a_full_one() {
        let s = seeded_store();
        let spaces = Spaces::seeded();
        let (_, scan) = compute_with(&s, FeedFilter::All, None, &spaces, None, None).unwrap_or_else(|e| unreachable!("{e}"));
        // New messages lift one listed and one unlisted (past the scan) conversation
        // to the top, and another listed conversation is archived.
        let now = now_millis();
        let new = |thread: &str| birdsong_core::IncomingMessage {
            external_id: format!("{thread}-new"),
            thread_key: thread.into(),
            thread_title: thread.into(),
            sender_handle: "them".into(),
            sent_at: now,
            body: "fresh".into(),
            ..Default::default()
        };
        let mut changed = HashSet::new();
        for thread in ["chat640", "chat3"] {
            let id = s.ingest("chat", AccountKind::Matrix, &new(thread)).unwrap_or_else(|e| unreachable!("{e}"));
            changed.extend(id);
        }
        let gone = scan.get(5).map(|i| i.conversation.id.clone()).unwrap_or_default();
        assert!(s.set_archived(&gone, true).is_ok());
        changed.insert(gone);
        assert_eq!(changed.len(), 3);
        let base = Some((scan.as_slice(), &changed));
        let (patched, patched_scan) = compute_with(&s, FeedFilter::All, None, &spaces, None, base).unwrap_or_else(|e| unreachable!("{e}"));
        let (full, full_scan) = compute_with(&s, FeedFilter::All, None, &spaces, None, None).unwrap_or_else(|e| unreachable!("{e}"));
        let ids = |v: &[FeedItem]| v.iter().map(|i| i.conversation.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&patched_scan), ids(&full_scan));
        assert_eq!(*patched_scan, *full_scan);
        assert_eq!(patched.items, full.items);
        assert_eq!(patched.badges, full.badges);
    }

    #[test]
    fn workspaces_filter_by_account_set_before_the_cap() {
        let s = seeded_store();
        let mut spaces = Spaces::seeded();
        assert!(spaces.activate("mail"));
        assert_eq!(shown(&s, &spaces), ["mail"]);
        assert!(spaces.activate("chats"));
        let chats = shown(&s, &spaces);
        assert_eq!(chats.len(), 400);
        assert!(chats.iter().all(|a| a == "chat"));
        let work = spaces.add("Work", Members::Accounts { ids: vec!["work".into(), "mail".into()] });
        assert!(spaces.activate(&work));
        assert_eq!(shown(&s, &spaces), ["work", "mail"]);
        let snap = compute(&s, FeedFilter::All, None, &spaces, None).unwrap_or_else(|e| unreachable!("{e}"));
        let ids: Vec<&str> = snap.badges.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(ids, ["inbox", "chats", "mail", work.as_str()]);
        assert_eq!(snap.badges.iter().find(|(i, _)| i == "chats").map(|(_, n)| *n), Some(0));
    }

    fn conversation(id: &str) -> Conversation {
        Conversation {
            id: id.into(),
            account_id: "a".into(),
            kind: AccountKind::Matrix,
            external_id: id.into(),
            title: id.into(),
            participants: vec![],
            last_activity: 0,
            unread_count: 0,
            archived: false,
            muted: false,
        }
    }

    fn ids(t: &(Conversation, Vec<Message>)) -> Vec<&str> {
        t.1.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn a_reload_keeps_older_pages_loaded_while_it_ran() {
        let shown = (conversation("c"), vec![message("m1", 1, false), message("m2", 2, false), message("m3", 3, false)]);
        // Asked for everything from m2 on, before m1 was paged in; m4 arrived.
        let page = |c: &str| ThreadPage { conversation: conversation(c), messages: vec![message("m2", 2, false), message("m3", 3, true), message("m4", 4, false)], total: 4 };
        let next = with_older(Some(&shown), page("c"));
        assert_eq!(ids(&next), ["m1", "m2", "m3", "m4"]);
        assert!(next.1.get(2).is_some_and(|m| m.outbound), "the reloaded copy wins");
        assert_eq!(ids(&with_older(None, page("c"))), ["m2", "m3", "m4"]);
        assert_eq!(ids(&with_older(Some(&shown), page("other"))), ["m2", "m3", "m4"]);
    }

    #[test]
    fn failed_sends_and_other_chats_are_left_alone() {
        let p = [pending(1, "c", 10_000, PendingState::Failed("offline".into())), pending(2, "other", 10_000, PendingState::Sending)];
        assert!(echoed(&p, "c", &[message("m1", 10_050, true)], &[]).is_empty());
    }
}
