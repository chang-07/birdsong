use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{
    AccountKind, AccountStatus, Conversation, ConnectorState, Engine, EngineEvent, FeedFilter, FeedItem, FeedQuery,
    Message, OutboxItem, OutboxStatus, SearchHit, Space, Store, ThreadPage,
};
use gpui_kit::{AsyncApp, Context, EventEmitter, WeakEntity};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::sources::SourceInfo;
use crate::views::View;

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
    /// Email Reply All: send to everyone on the thread's newest message.
    reply_all: bool,
}

/// How a pending send goes out.
#[derive(Debug, PartialEq, Eq)]
enum SendKind {
    Files,
    ReplyAll,
    Reply,
}

impl PendingSend {
    fn kind(&self) -> SendKind {
        if !self.files.is_empty() {
            SendKind::Files
        } else if self.reply_all && self.reply.is_none() {
            SendKind::ReplyAll
        } else {
            SendKind::Reply
        }
    }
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
    counts: birdsong_core::InboxCounts,
    unread_total: i64,
}

/// The id of the draft open in the editor, readable from background threads
/// (auto-draft cleanup runs off the main thread). Kept in step by [`Model::set_outbox_editing`].
static EDITING_DRAFT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The draft open in the drafts editor, if any. Pass it to `delete_stale_auto_drafts`.
pub fn editing_draft() -> Option<String> {
    EDITING_DRAFT.lock().ok().and_then(|g| g.clone())
}

pub struct Model {
    pub engine: Arc<Engine>,
    pub store: Arc<Store>,
    pub mode: Mode,
    /// Inbox, Chats or Mail. Archive (`filter`) and an account (`account_filter`)
    /// show instead of it while set.
    pub view: View,
    pub filter: FeedFilter,
    pub account_filter: Option<String>,
    /// Personal or Work while the sidebar switch is on one of them; `None` for All.
    /// It narrows the lists, their counts and search. The Dock badge ignores it.
    pub space: Option<Space>,
    /// Each account's space, from the account list. Set it with [`Model::set_spaces`].
    spaces: HashMap<String, Space>,
    pub items: Vec<FeedItem>,
    /// Conversation counts for the sidebar and list header, within `space`.
    pub counts: birdsong_core::InboxCounts,
    /// Unread conversations across all accounts, whatever `space` is.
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
    /// Accounts that cannot read their data because Full Disk Access is off.
    /// Empty when access is on or no account needs it.
    pub disk_access_missing: Vec<&'static str>,
    pub outbox: Vec<OutboxItem>,
    /// The draft open in the editor of the drafts sheet, kept from cleanup.
    /// Set it with [`Model::set_outbox_editing`]; background work reads it with [`editing_draft`].
    pub outbox_editing: Option<String>,
    /// Drafts whose send is running, so a second click does nothing.
    pub sending: HashSet<String>,
    pub sidebar_hidden: bool,
    pub outbox_open: bool,
    pub error: Option<String>,
    pub reply_to: Option<Message>,
    /// The email composer sends Reply All (everyone on the newest message), not Reply.
    pub reply_all: bool,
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
    view_selection: std::collections::HashMap<View, String>,
    /// The conversation opened in Inbox. It stays listed after it is read, until
    /// another one opens or the view changes.
    inbox_keep: Option<String>,
    reselect: bool,
    /// How many conversations the list asks for. It grows by [`FEED_PAGE`] when the
    /// list scrolls to its end, and goes back to one page when the list changes.
    feed_limit: usize,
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
            view: View::Inbox,
            filter: FeedFilter::All,
            account_filter: None,
            space: None,
            spaces: HashMap::new(),
            items: vec![],
            counts: Default::default(),
            unread_total: 0,
            selected: None,
            thread: None,
            thread_total: 0,
            older_gen: 0,
            older_loading: false,
            search: String::new(),
            hits: vec![],
            outbox: vec![],
            outbox_editing: None,
            sending: HashSet::new(),
            sidebar_hidden: false,
            outbox_open: false,
            error: None,
            assistant,
            reply_to: None,
            reply_all: false,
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
            view_selection: std::collections::HashMap::new(),
            inbox_keep: None,
            reselect: false,
            feed_limit: FEED_PAGE,
            disk_access_missing: Vec::new(),
        };
        m.reload(cx);
        m.load_outbox(cx);
        if std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_none() {
            Self::watch_disk_access(cx);
        }
        m
    }

    /// Checks Full Disk Access at launch and every 15 seconds after. macOS can
    /// turn it off without telling anyone (a new bundle id or signature does),
    /// and then iMessage and Apple Mail stop silently. When access comes back,
    /// their connectors restart at once instead of waiting out their backoff.
    fn watch_disk_access(cx: &mut Context<Self>) {
        use birdsong_local::disk_access;
        cx.spawn(async move |this, cx| {
            loop {
                let (missing, ids) = cx
                    .background_executor()
                    .spawn(async {
                        let accounts = birdsong_core::Configuration::load(&birdsong_core::paths::config())
                            .map(|c| c.accounts)
                            .unwrap_or_default();
                        let missing =
                            if disk_access::needed(&accounts) && !disk_access::granted() { disk_access::affected(&accounts) } else { Vec::new() };
                        let ids: Vec<String> = accounts
                            .iter()
                            .filter(|a| matches!(a.kind, birdsong_core::ConfigKind::Imessage | birdsong_core::ConfigKind::Applemail | birdsong_core::ConfigKind::Whatsapp))
                            .map(|a| a.id.clone())
                            .collect();
                        (missing, ids)
                    })
                    .await;
                if this.update(cx, |m, cx| m.set_disk_access(missing, &ids, cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(15)).await;
            }
        })
        .detach();
    }

    fn set_disk_access(&mut self, missing: Vec<&'static str>, ids: &[String], cx: &mut Context<Self>) {
        if missing == self.disk_access_missing {
            return;
        }
        let restored = !self.disk_access_missing.is_empty() && missing.is_empty();
        self.disk_access_missing = missing;
        if restored {
            for id in ids {
                self.engine.restart(id);
            }
        }
        cx.notify();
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
        let (view, filter, account, keep) = (self.view, self.filter, self.account_filter.clone(), self.inbox_keep.clone());
        let limit = self.feed_limit;
        let space = self.space_accounts();
        // When the open thread needs reloading too, read it in the same task so the
        // feed and the thread land in one update and one redraw, not two.
        let page_for = thread.then(|| self.thread_request()).flatten();
        let selection_gen = self.selection_gen;
        let task = cx.background_executor().spawn(async move {
            let snap = compute(&store, view, filter, account, space.as_deref(), keep, limit);
            let page = page_for.map(|(id, from)| {
                let page = read_thread(&store, &id, from.as_deref());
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
                    Ok(s) => m.apply(s, thread, page, cx),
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
            || self.counts != s.counts
            || self.unread_total != s.unread_total
            || self.companion != s.companion;
        if fresh_items {
            self.items = s.items;
        }
        self.counts = s.counts;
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
        self.keep_in_inbox();
        self.reply_to = None;
        self.reply_all = false;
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
        let task = cx.background_executor().spawn(async move { read_thread(&store, &id, from.as_deref()) });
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
        self.run_search(cx);
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.search_gen += 1;
        let generation = self.search_gen;
        if !self.is_searching() {
            self.hits.clear();
            cx.notify();
            return;
        }
        let store = self.store.clone();
        let query = self.search.clone();
        let space = self.space_accounts();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(60)).await;
            if this.read_with(cx, |m, _| m.search_gen != generation).unwrap_or(true) {
                return;
            }
            let hits = cx.background_executor().spawn(async move { store.search_in(&query, 80, space.as_deref()) }).await;
            let _ = this.update(cx, |m, cx| {
                if m.search_gen == generation {
                    m.hits = hits.unwrap_or_default();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// While Inbox shows, the open conversation stays listed after it is read.
    fn keep_in_inbox(&mut self) {
        let inbox = self.view == View::Inbox && self.filter == FeedFilter::All && self.account_filter.is_none();
        self.inbox_keep = if inbox { self.selected.clone() } else { None };
    }

    /// The count the sidebar shows next to a view: its unread conversations.
    pub fn view_unread(&self, view: View) -> usize {
        let c = &self.counts;
        let n = match view {
            View::Inbox => c.unread,
            View::Chats => c.unread - c.mail_unread,
            View::Mail => c.mail_unread,
        };
        usize::try_from(n).unwrap_or(0)
    }

    /// Whether the list shows `view` (not Archive, an account, or another screen).
    pub fn showing(&self, view: View) -> bool {
        self.mode == Mode::Inbox && self.view == view && self.filter == FeedFilter::All && self.account_filter.is_none()
    }

    pub fn show_view(&mut self, view: View, cx: &mut Context<Self>) {
        let switching = self.view != view;
        let reset = self.mode != Mode::Inbox || self.filter != FeedFilter::All || self.account_filter.is_some();
        if !switching && !reset {
            return;
        }
        self.mode = Mode::Inbox;
        self.filter = FeedFilter::All;
        self.account_filter = None;
        // A conversation read in Inbox leaves it once the view changes.
        self.inbox_keep = None;
        self.feed_limit = FEED_PAGE;
        if switching {
            match self.selected.take() {
                Some(sel) => self.view_selection.insert(self.view, sel),
                None => self.view_selection.remove(&self.view),
            };
            self.view = view;
            self.selected = self.view_selection.get(&view).cloned();
            self.reselect = true;
        }
        self.reload(cx);
        cx.notify();
    }

    /// The accounts of the space the switch is on; `None` for All.
    fn space_accounts(&self) -> Option<Vec<String>> {
        let space = self.space?;
        Some(self.spaces.iter().filter(|(_, s)| **s == space).map(|(id, _)| id.clone()).collect())
    }

    /// Whether an account shows under the switch as it is now.
    pub fn in_space(&self, account_id: &str) -> bool {
        self.space.is_none_or(|s| self.spaces.get(account_id) == Some(&s))
    }

    /// The switch shows only when there is something to switch between.
    pub fn has_spaces(&self) -> bool {
        has_both(self.spaces.values().copied())
    }

    /// Takes the account list's labels. The switch goes back to All once it has no use.
    pub fn set_spaces(&mut self, spaces: HashMap<String, Space>, cx: &mut Context<Self>) {
        if self.spaces == spaces {
            return;
        }
        self.spaces = spaces;
        if self.space.is_some() {
            if !self.has_spaces() {
                self.space = None;
            }
            self.inbox_keep = None;
            self.reload(cx);
            self.run_search(cx);
        }
        cx.notify();
    }

    pub fn set_space(&mut self, space: Option<Space>, cx: &mut Context<Self>) {
        let same = self.space == space && self.account_filter.is_none();
        if same && self.mode == Mode::Inbox {
            return;
        }
        self.mode = Mode::Inbox;
        if !same {
            self.space = space;
            self.account_filter = None;
            self.inbox_keep = None;
            self.feed_limit = FEED_PAGE;
            // The open conversation stays if the new list has it; else its first one opens.
            self.reselect = true;
            self.reload(cx);
            self.run_search(cx);
        }
        cx.notify();
    }

    pub fn open_conversation(&mut self, id: &str, cx: &mut Context<Self>) {
        let listed = self.items.iter().any(|i| i.conversation.id == id);
        if !listed && let Ok(Some(c)) = self.store.conversation_meta(id) {
            // Inbox lists any conversation while it is open; Chats and Mail only their own kind.
            let target = if self.view == View::Inbox { View::Inbox } else { View::for_kind(c.kind) };
            if !self.in_space(&c.account_id) {
                self.space = None;
            }
            self.show_view(target, cx);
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
        self.inbox_keep = None;
        self.feed_limit = FEED_PAGE;
        self.reload(cx);
        cx.notify();
    }

    pub fn set_account_filter(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.mode = Mode::Inbox;
        self.account_filter = id;
        self.inbox_keep = None;
        self.feed_limit = FEED_PAGE;
        self.reload(cx);
        cx.notify();
    }

    /// True when the list may have more conversations than it shows: the last query
    /// filled its whole limit.
    pub fn feed_has_more(&self) -> bool {
        has_more(self.items.len(), self.feed_limit)
    }

    /// Asks for one more page of conversations. Does nothing while a larger page is
    /// already on its way, so the list can call it on each frame that shows its end.
    pub fn show_more(&mut self, cx: &mut Context<Self>) {
        if let Some(next) = next_limit(self.items.len(), self.feed_limit) {
            self.feed_limit = next;
            self.reload(cx);
        }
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
        self.enqueue(id, caption, files, None, false, cx);
    }

    pub fn send(&mut self, body: String, cx: &mut Context<Self>) {
        let Some(c) = self.selected_conversation() else { return };
        let id = c.id.clone();
        let reply_all = std::mem::take(&mut self.reply_all) && self.can_reply_all();
        let reply = self.reply_to.take().filter(|m| m.conversation_id == id).map(|m| m.id);
        self.enqueue(id, body, Vec::new(), reply, reply_all, cx);
    }

    /// Whether the open thread is email whose account can Reply All.
    pub fn can_reply_all(&self) -> bool {
        self.selected_conversation()
            .is_some_and(|c| c.kind == AccountKind::Email && self.engine.supports_reply_all(&c.account_id))
    }

    pub fn set_reply_all(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.reply_all != on {
            self.reply_all = on;
            cx.notify();
        }
    }

    fn enqueue(
        &mut self,
        conversation_id: String,
        body: String,
        files: Vec<std::path::PathBuf>,
        reply: Option<String>,
        reply_all: bool,
        cx: &mut Context<Self>,
    ) {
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
            reply_all,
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
                match p.kind() {
                    SendKind::Reply => engine.send_reply(&p.conversation_id, &p.body, p.reply.as_deref()).await,
                    SendKind::ReplyAll => engine.send_reply_all(&p.conversation_id, &p.body).await,
                    SendKind::Files => {
                        let caption = Some(p.body.as_str()).filter(|c| !c.is_empty());
                        engine.send_files(&p.conversation_id, &p.files, caption).await
                    }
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

    /// Marks the draft open in the editor, so cleanup on any thread leaves it alone.
    pub fn set_outbox_editing(&mut self, id: Option<String>) {
        if let Ok(mut slot) = EDITING_DRAFT.lock() {
            slot.clone_from(&id);
        }
        self.outbox_editing = id;
    }

    /// Loads the drafts to approve, and the failed sends so their text is not lost.
    pub fn load_outbox(&mut self, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let task = cx.background_executor().spawn(async move {
            // Read when the cleanup runs, so a draft opened meanwhile is kept too.
            let _ = store.delete_stale_auto_drafts(editing_draft().as_deref());
            let mut items = store.outbox(Some(OutboxStatus::Pending))?;
            items.extend(store.outbox(Some(OutboxStatus::Failed))?);
            Ok::<_, birdsong_core::StoreError>(items)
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

    pub fn failed_outbox(&self) -> impl Iterator<Item = &OutboxItem> {
        self.outbox.iter().filter(|o| o.status == OutboxStatus::Failed)
    }

    /// Puts a failed send back in the drafts to approve. It does not send: the person still presses Send.
    pub fn retry_failed(&mut self, id: &str, cx: &mut Context<Self>) {
        let (store, id) = (self.store.clone(), id.to_string());
        self.run_draft_change(cx, move || {
            if store.retry_failed_draft(&id, "user")? {
                Ok(())
            } else {
                Err(birdsong_core::OutboxError::Dispatch("This draft is no longer in the failed list.".into()))
            }
        });
    }

    pub fn discard_failed(&mut self, id: &str, cx: &mut Context<Self>) {
        let (store, id) = (self.store.clone(), id.to_string());
        self.run_draft_change(cx, move || {
            store.discard_failed_draft(&id, "user")?;
            Ok(())
        });
    }

    pub fn approve(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.sending.insert(id.clone()) {
            return;
        }
        cx.notify();
        let done = id.clone();
        let engine = self.engine.clone();
        let rt = engine.runtime().clone();
        let task = cx.background_executor().spawn(async move { rt.spawn(async move { engine.approve(&id, "user").await }).await });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |m, cx| {
                m.sending.remove(&done);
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
        // Show the new text at once, so a Send right after Save sends it.
        if let Some(item) = self.outbox.iter_mut().find(|o| o.id == id) {
            item.body = body.to_string();
        }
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
        let list = match self.filter {
            FeedFilter::Archived => "Archive",
            FeedFilter::Unread => "Unread",
            FeedFilter::All => self.view.name(),
        };
        self.space.map_or_else(|| list.into(), |s| format!("{} {list}", s.name()))
    }

    /// The quiet count next to the list heading: unread in Inbox, all in Chats and Mail.
    pub fn list_count(&self) -> Option<String> {
        if self.filter != FeedFilter::All || self.account_filter.is_some() {
            return None;
        }
        let c = &self.counts;
        let (n, what) = match self.view {
            View::Inbox => (c.unread, "unread"),
            View::Chats => (c.total - c.mail_total, if c.total - c.mail_total == 1 { "conversation" } else { "conversations" }),
            View::Mail => (c.mail_total, if c.mail_total == 1 { "thread" } else { "threads" }),
        };
        (n > 0).then(|| format!("{n} {what}"))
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

/// A page of a thread, with the newest mail's HTML made ready to lay out. Parsing can
/// take a few milliseconds, so this runs off the main thread.
fn read_thread(store: &Store, id: &str, from: Option<&str>) -> Result<Option<ThreadPage>, birdsong_core::StoreError> {
    let mut page = store.conversation_window(id, from, THREAD_PAGE)?;
    for m in page.iter_mut().flat_map(|p| &mut p.messages) {
        m.html = m.html.take().and_then(|h| READABLE.lock().get_or_make(&m.id, &h, birdsong_mail::reader::readable));
    }
    Ok(page)
}

/// Readable HTML of recently opened messages, so opening a thread again does not parse
/// its mail again. Keyed by message id and a hash of the HTML, so a changed body is
/// parsed afresh.
static READABLE: std::sync::LazyLock<parking_lot::Mutex<ReadableCache>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(ReadableCache::new(READABLE_CACHE_CAP)));
const READABLE_CACHE_CAP: usize = 64;

/// A small least-recently-used map from (message id, HTML hash) to the reader's output.
pub(crate) struct ReadableCache {
    cap: usize,
    tick: u64,
    entries: std::collections::HashMap<(String, u64), (u64, Option<String>)>,
}

impl ReadableCache {
    pub(crate) fn new(cap: usize) -> Self {
        Self { cap: cap.max(1), tick: 0, entries: std::collections::HashMap::new() }
    }

    /// The cached result for this message and HTML, or `make(html)`, remembered.
    /// `make` runs with the lock held, so two loads of one message never both parse it.
    pub(crate) fn get_or_make(&mut self, id: &str, html: &str, make: impl FnOnce(&str) -> Option<String>) -> Option<String> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        html.hash(&mut h);
        let key = (id.to_string(), h.finish());
        self.tick = self.tick.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.0 = self.tick;
            return entry.1.clone();
        }
        let made = make(html);
        if self.entries.len() >= self.cap
            && let Some(oldest) = self.entries.iter().min_by_key(|(_, (t, _))| *t).map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, (self.tick, made.clone()));
        made
    }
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
                // An account that just came up (Beeper Desktop started, a token was
                // saved) can serve the images that failed while it was down.
                if state == ConnectorState::Live && !m.engine.statuses().iter().any(|s| s.account.id == id && s.state == ConnectorState::Live) {
                    crate::media::forget_failures();
                }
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

/// How many conversations a list loads at a time.
pub(crate) const FEED_PAGE: usize = 400;

fn has_more(shown: usize, limit: usize) -> bool {
    shown >= limit
}

/// The next, larger limit, or `None` when the list does not fill the current one
/// (there is nothing more, or a larger page is already loading).
fn next_limit(shown: usize, limit: usize) -> Option<usize> {
    has_more(shown, limit).then(|| limit.saturating_add(FEED_PAGE))
}

fn has_both(spaces: impl Iterator<Item = Space>) -> bool {
    let (mut personal, mut work) = (false, false);
    for s in spaces {
        match s {
            Space::Personal => personal = true,
            Space::Work => work = true,
        }
    }
    personal && work
}

/// A feed snapshot for `view`, or for Archive or one account when `filter` or
/// `account` is set. `space` limits it to those accounts. In Inbox, `keep` stays
/// listed after it is read.
pub(crate) fn compute(
    store: &Store,
    view: View,
    filter: FeedFilter,
    account: Option<String>,
    space: Option<&[String]>,
    keep: Option<String>,
    limit: usize,
) -> Result<Snapshot, birdsong_core::StoreError> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let plain = filter == FeedFilter::All && account.is_none();
    let query = if plain {
        let accounts: Vec<(String, AccountKind)> = match view {
            View::Inbox => vec![],
            _ => store.accounts()?.into_iter().map(|a| (a.id, a.kind)).collect(),
        };
        FeedQuery {
            filter: if view == View::Inbox { FeedFilter::Unread } else { FeedFilter::All },
            account_id: None,
            account_ids: match (view.resolve(&accounts), space) {
                (Some(ids), Some(space)) => Some(ids.into_iter().filter(|id| space.contains(id)).collect()),
                (None, Some(space)) => Some(space.to_vec()),
                (ids, None) => ids,
            },
            keep: keep.filter(|_| view == View::Inbox),
            limit,
        }
    } else {
        // A chosen account shows whatever the space.
        let account_ids = if account.is_none() { space.map(<[String]>::to_vec) } else { None };
        FeedQuery { filter, account_id: account, account_ids, keep: None, limit }
    };
    let items = store.feed(&query)?;
    let companion = store
        .conversation_by_external(crate::companion::ACCOUNT_ID, crate::companion::THREAD)?
        .map(|c| (c.id, c.unread_count));
    let all = store.counts()?;
    let counts = if space.is_some() { store.counts_in(space)? } else { all };
    Ok(Snapshot { companion, counts, unread_total: all.unread, items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use birdsong_core::now_millis;

    #[test]
    fn the_feed_grows_one_page_at_a_time_only_when_full() {
        assert!(has_more(FEED_PAGE, FEED_PAGE));
        assert!(!has_more(FEED_PAGE - 1, FEED_PAGE));
        assert_eq!(next_limit(FEED_PAGE, FEED_PAGE), Some(2 * FEED_PAGE));
        // A larger page is loading: the list still shows the old count.
        assert_eq!(next_limit(FEED_PAGE, 2 * FEED_PAGE), None);
        // Everything is listed.
        assert_eq!(next_limit(12, FEED_PAGE), None);
    }

    #[test]
    fn readable_html_is_parsed_once_per_message() {
        let mut cache = ReadableCache::new(2);
        let mut calls = 0;
        let mut read = |cache: &mut ReadableCache, id: &str, html: &str| {
            cache.get_or_make(id, html, |h| {
                calls += 1;
                Some(format!("<p>{h}</p>"))
            })
        };
        assert_eq!(read(&mut cache, "m1", "a").as_deref(), Some("<p>a</p>"));
        assert_eq!(read(&mut cache, "m1", "a").as_deref(), Some("<p>a</p>"));
        read(&mut cache, "m2", "b");
        read(&mut cache, "m1", "a"); // m1 is now the most recent
        read(&mut cache, "m3", "c"); // evicts m2
        read(&mut cache, "m1", "a");
        read(&mut cache, "m1", "changed"); // a new body is parsed afresh
        drop(read);
        assert_eq!(calls, 4);
        let mut none_calls = 0;
        let mut cache = ReadableCache::new(4);
        for _ in 0..3 {
            assert_eq!(cache.get_or_make("x", "h", |_| { none_calls += 1; None }), None);
        }
        assert_eq!(none_calls, 1, "a None result is cached too");
    }

    fn pending(id: u64, conversation: &str, started: i64, state: PendingState) -> PendingSend {
        PendingSend { id, conversation_id: conversation.into(), body: "hi".into(), files: vec![], started, state, reply: None, reply_all: false }
    }

    #[test]
    fn reply_all_is_its_own_send() {
        let base = pending(1, "c", 0, PendingState::Sending);
        assert_eq!(base.kind(), SendKind::Reply);
        let all = PendingSend { reply_all: true, ..base.clone() };
        assert_eq!(all.kind(), SendKind::ReplyAll);
        let quoting = PendingSend { reply: Some("m".into()), ..all.clone() };
        assert_eq!(quoting.kind(), SendKind::Reply, "a reply to one message stays a reply");
        let files = PendingSend { files: vec!["/tmp/x".into()], ..all };
        assert_eq!(files.kind(), SendKind::Files);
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

    fn read_message(thread: &str) -> birdsong_core::IncomingMessage {
        birdsong_core::IncomingMessage {
            external_id: format!("{thread}-1"),
            thread_key: thread.into(),
            thread_title: thread.into(),
            sender_handle: "them".into(),
            sent_at: now_millis() - 40 * 86_400_000,
            body: "hi".into(),
            read: true,
            ..Default::default()
        }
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

    fn shown(s: &Store, view: View, keep: Option<String>) -> Vec<String> {
        let snap = compute(s, view, FeedFilter::All, None, None, keep, FEED_PAGE).unwrap_or_else(|e| unreachable!("{e}"));
        snap.items.iter().map(|i| i.conversation.account_id.clone()).collect()
    }

    #[test]
    fn mail_lists_every_mail_thread_and_no_chats() {
        let s = seeded_store();
        assert!(s.ingest_batch("mail", AccountKind::Email, &[read_message("read-mail")]).is_ok());
        assert_eq!(shown(&s, View::Mail, None), ["mail", "mail"]);
    }

    #[test]
    fn chats_list_every_chat_and_no_mail_before_the_cap() {
        let s = seeded_store();
        let chats = shown(&s, View::Chats, None);
        assert_eq!(chats.len(), 400);
        assert!(chats.iter().all(|a| a != "mail"));
        // Read chats count too: the 650 read ones plus the unread work chat.
        let snap = compute(&s, View::Chats, FeedFilter::All, None, None, None, FEED_PAGE).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(snap.counts.total - snap.counts.mail_total, 651);
        assert_eq!(snap.counts.unread - snap.counts.mail_unread, 1);
        assert_eq!(snap.counts.mail_unread, 1);
    }

    #[test]
    fn inbox_lists_unread_from_every_account() {
        let s = seeded_store();
        assert_eq!(shown(&s, View::Inbox, None), ["work", "mail"]);
    }

    #[test]
    fn a_space_narrows_every_list_and_count_but_not_the_badge() {
        let s = seeded_store();
        let work: Vec<String> = vec!["work".into(), "mail".into()];
        let (chat, mail) = work.split_at(1);
        let snap = |view, filter, account: Option<&str>, space: &[String]| {
            compute(&s, view, filter, account.map(Into::into), Some(space), None, FEED_PAGE).unwrap_or_else(|e| unreachable!("{e}"))
        };
        let accounts = |snap: &Snapshot| snap.items.iter().map(|i| i.conversation.account_id.clone()).collect::<Vec<_>>();

        let inbox = snap(View::Inbox, FeedFilter::All, None, chat);
        assert_eq!(accounts(&inbox), ["work"]);
        assert_eq!((inbox.counts.unread, inbox.counts.mail_unread, inbox.unread_total), (1, 0, 2));
        assert_eq!(accounts(&snap(View::Chats, FeedFilter::All, None, &work)), ["work"]);
        assert_eq!(accounts(&snap(View::Mail, FeedFilter::All, None, &work)), ["mail"]);
        assert!(accounts(&snap(View::Mail, FeedFilter::All, None, chat)).is_empty());
        assert_eq!(accounts(&snap(View::Inbox, FeedFilter::All, Some("mail"), chat)), ["mail"], "a chosen account wins");

        assert!(inbox.items.first().is_some_and(|i| s.set_archived(&i.conversation.id, true).is_ok()));
        assert_eq!(accounts(&snap(View::Inbox, FeedFilter::Archived, None, chat)), ["work"]);
        assert!(accounts(&snap(View::Inbox, FeedFilter::Archived, None, mail)).is_empty());
    }

    #[test]
    fn the_switch_needs_both_spaces() {
        assert!(!has_both([].into_iter()));
        assert!(!has_both([Space::Work, Space::Work].into_iter()));
        assert!(has_both([Space::Work, Space::Personal].into_iter()));
    }

    #[test]
    fn inbox_keeps_the_open_conversation_after_it_is_read() {
        let s = seeded_store();
        let feed = s.feed(&FeedQuery { filter: FeedFilter::Unread, ..Default::default() }).unwrap_or_default();
        let Some(open) = feed.iter().find(|i| i.conversation.account_id == "work").map(|i| i.conversation.id.clone()) else {
            unreachable!("the work chat is unread")
        };
        assert!(s.mark_read(&open, true).is_ok());
        assert_eq!(shown(&s, View::Inbox, Some(open.clone())), ["work", "mail"], "still open: still listed");
        assert_eq!(shown(&s, View::Inbox, None), ["mail"], "another one opened: it leaves");
        // Archive and account lists ignore it.
        let archive = compute(&s, View::Inbox, FeedFilter::Archived, None, None, Some(open), FEED_PAGE).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(archive.items.is_empty());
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
