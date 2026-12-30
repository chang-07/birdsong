use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use birdsong_core::{AccountKind, FeedFilter, FeedItem, Message, Space, text};
use gpui_kit::component::input::{Input, InputEditsEvent, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use gpui_kit::prelude::*;
use gpui_kit::component::Sizable;

use crate::calendar::{CalendarView, CalendarViewEvent};
use crate::accounts::{AccountsEvent, AccountsUi, OpenAccounts, ShowOnboarding};
use crate::avatar::avatar;
use crate::model::SWIPE_MAX;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenuItem};
use gpui_kit::component::Icon;
use crate::format;
use crate::model::{Mode, Model, ModelEvent, PendingSend, PendingState};
use crate::views::View;
use crate::palette::{Command, Palette, PaletteEvent, Scope};
use crate::sources::SourceInfo;
use crate::theme::{Theme, hex, sender_tint};

actions!(
    birdsong,
    [
        OpenPalette,
        FocusSearch,
        NextChat,
        PrevChat,
        Archive,
        ToggleRead,
        Mute,
        Reply,
        ToggleSidebar,
        OpenApprovals,
        GoInbox,
        GoChats,
        GoMail,
        ShowArchived,
        Dismiss,
        SendMessage,
        GoCalendar,
        ChatSwitcher,
        AgentSwitcher,
        OpenNextChat,
        OpenPrevChat,
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("j", NextChat, Some("ConversationList")),
        KeyBinding::new("k", PrevChat, Some("ConversationList")),
        KeyBinding::new("down", NextChat, Some("ConversationList")),
        KeyBinding::new("up", PrevChat, Some("ConversationList")),
        KeyBinding::new("e", Archive, Some("ConversationList")),
        KeyBinding::new("r", Reply, Some("ConversationList")),
        KeyBinding::new("enter", Reply, Some("ConversationList")),
        KeyBinding::new("escape", Dismiss, Some("Workspace")),
        KeyBinding::new("cmd-enter", SendMessage, Some("Composer")),
        KeyBinding::new(crate::keymap::APPROVALS_ALT, OpenApprovals, None),
    ]);
}

pub struct Workspace {
    model: Entity<Model>,
    search: Entity<InputState>,
    /// The search field shows only while it is in use; a search icon stands in for it.
    search_open: bool,
    composer: Entity<TextareaState>,
    pub(crate) outbox_edit: Option<(String, Entity<TextareaState>)>,
    /// Send ignores clicks until then: Save and Send sit in the same place,
    /// so the second click of a double-click on Save must not send.
    send_blocked_until: Option<std::time::Instant>,
    keyboard_nav: bool,
    drafts: HashMap<String, String>,
    composer_conv: Option<String>,
    mention: Option<crate::mention::Mention>,
    emoji: Option<crate::mention::Mention>,
    auto_select: bool,
    booting: bool,
    read_intent: Option<String>,
    thread_cache: Rc<RefCell<crate::bubble::Cache>>,
    content_gen: std::cell::Cell<(u64, u64, u64, bool)>,
    mention_roster: RefCell<crate::mention::Roster>,
    thread_list: ListState,
    thread_key: Option<ThreadKey>,
    list_scroll: UniformListScrollHandle,
    /// The conversation rows, drawn as a cached view; see [`ConversationList`].
    conversations: Entity<ConversationList>,
    focus: FocusHandle,
    list_focus: FocusHandle,
    palette: Option<Entity<Palette>>,
    /// The open palette's events; dropped with the palette.
    palette_sub: Option<Subscription>,
    calendar: Entity<CalendarView>,
    pub(crate) accounts: Entity<AccountsUi>,
    toast: Option<(String, u64)>,
    toast_gen: u64,
    list_width: f32,
    drag_origin: Option<(f32, f32)>,
    assistant_view: Entity<crate::assistant::AssistantView>,
    /// Every image in the window loads through this, so decoded images are bounded.
    images: Entity<crate::image_lru::ImageLru>,
    _subs: Vec<Subscription>,
}

/// A conversation row, and the 1 pt gap under it.
const ROW_HEIGHT: f32 = 53.0;
/// The gap between the window edge and the content panel.
const PANEL_INSET: f32 = 8.;
/// The sidebar's width, its right padding included.
pub(crate) const SIDEBAR_WIDTH: f32 = 240.;
/// The height of the list and thread headers.
const HEADER_HEIGHT: f32 = 48.;
/// The widest the thread and composer column grows.
const CONTENT_MAX: f32 = 720.;
const EMOJI_SHOWN: usize = 6;
/// Scrolling to within this many messages of the oldest one loaded fetches the
/// page before it.
const OLDER_MARGIN: usize = 30;

/// What the thread list was last laid out for: conversation, its first loaded
/// message, how many messages, and how many pending sends below them.
type ThreadKey = (String, Option<String>, usize, usize);

impl Workspace {
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search or ask"));
        let composer =
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).submit_on_enter(true).placeholder("Message"));
        let mut subs = vec![];
        // With the window gone the app only syncs, so let SQLite hand back the page cache
        // the window's queries warmed up, and the heap its freed pages.
        let store = model.read(cx).store.clone();
        cx.on_release(move |_, cx| {
            cx.background_spawn(async move {
                store.release_memory();
                crate::background::trim_heap();
            })
            .detach()
        })
        .detach();
        // Launch allocates and frees a lot (feed, threads, first frames); once it has
        // settled, give the freed pages back. (A recurring trim was measured too: what
        // browsing leaves behind is live caches, not freed pages, so it bought nothing.)
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(20)).await;
            cx.background_spawn(async { crate::background::trim_heap() }).await;
        })
        .detach();
        subs.push(cx.subscribe(&search, |this, s, ev: &InputEvent, cx| match ev {
            InputEvent::Change => {
                let text = s.read(cx).value().to_string();
                this.model.update(cx, |m, cx| m.set_search(text, cx));
            }
            // An empty field that loses focus folds back into its icon.
            InputEvent::Blur if s.read(cx).value().is_empty() => {
                this.search_open = false;
                cx.notify();
            }
            _ => {}
        }));
        subs.push(cx.subscribe_in(&composer, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { secondary: false, shift: false } => {
                if this.mention.is_some() {
                    this.pick_mention(None, window, cx);
                } else if this.emoji.is_some() {
                    this.pick_emoji(None, window, cx);
                } else {
                    this.send(window, cx);
                }
            }
            InputEvent::Change => {
                this.update_mention(cx);
                this.update_emoji(cx);
            }
            InputEvent::Blur if this.mention.take().is_some() | this.emoji.take().is_some() => cx.notify(),
            _ => {}
        }));
        subs.push(cx.subscribe_in(&composer, window, |this, _, ev: &InputEditsEvent, window, cx| {
            if ev.edits().last().is_some_and(|(e, _)| e.new_end_byte > e.start_byte) {
                this.expand_shortcode(window, cx);
            }
        }));
        subs.push(cx.subscribe_in(&model, window, |this, _, ev: &ModelEvent, window, cx| match ev {
            ModelEvent::Reselected => {
                this.read_intent = this.model.read(cx).selected.clone();
                this.mark_read_if_intended(window, cx);
                if this.model.read(cx).mode == Mode::Inbox {
                    this.composer.update(cx, |s, cx| s.focus(window, cx));
                }
            }
            ModelEvent::SelectionChanged { auto } => {
                this.reveal_selection(cx);
                let selected = this.model.read(cx).selected.clone();
                let automatic = std::mem::take(&mut this.auto_select) || *auto;
                this.read_intent = if automatic { None } else { selected.clone() };
                this.swap_draft(selected, window, cx);
                let from_keys = std::mem::take(&mut this.keyboard_nav) && this.list_focus.is_focused(window);
                let m = this.model.read(cx);
                if !from_keys && m.selected.is_some() && m.mode == Mode::Inbox {
                    this.composer.update(cx, |s, cx| s.focus(window, cx));
                }
            }
            ModelEvent::ReplyStarted => this.composer.update(cx, |s, cx| s.focus(window, cx)),
            ModelEvent::Toast(t) => this.show_toast(t.clone(), cx),
        }));
        subs.push(cx.observe_in(&model, window, |this, _, window, cx| {
            let (loaded, outbox_open) = {
                let m = this.model.read(cx);
                (m.is_loaded(), m.outbox_open)
            };
            if loaded && this.booting {
                this.booting = false;
                this.auto_select = false;
            }
            if !outbox_open && this.outbox_edit.take().is_some() {
                this.model.update(cx, |m, _| m.set_outbox_editing(None));
            }
            this.sync_thread(window, cx);
            if this.focus.is_focused(window) && this.palette.is_none() && this.model.read(cx).mode == Mode::Inbox {
                window.focus(&this.list_focus, cx);
            }
            cx.notify();
        }));
        subs.push(cx.observe_window_activation(window, |this, window, cx| this.mark_read_if_intended(window, cx)));
        caret_policy(window, cx);
        subs.push(cx.observe_window_activation(window, |_, window, cx| caret_policy(window, cx)));
        subs.push(cx.on_focus_lost(window, |this, window, cx| this.restore_focus(window, cx)));
        // A closed sheet drops its focus handle; give focus back to the list so j/k and arrows work.
        subs.push(cx.observe_global_in::<crate::settings::Slot>(window, |this, window, cx| this.sheet_changed(window, cx)));
        subs.push(cx.observe_global_in::<crate::shortcuts::Slot>(window, |this, window, cx| this.sheet_changed(window, cx)));
        let calendar = cx.new(|cx| CalendarView::new(model.clone(), cx));
        subs.push(cx.observe(&calendar, |_, _, cx| cx.notify()));
        subs.push(cx.subscribe(&calendar, |this, _, ev: &CalendarViewEvent, cx| match ev {
            CalendarViewEvent::Ask(prompt) => crate::assistant::ask(&this.model, prompt, cx),
        }));
        let assistant_view = cx.new(|cx| crate::assistant::AssistantView::new(model.clone(), window, cx));
        let accounts = cx.new(|cx| AccountsUi::new(model.clone(), cx));
        subs.push(cx.subscribe_in(&accounts, window, |this, _, ev: &AccountsEvent, window, cx| match ev {
            AccountsEvent::Closed => this.restore_focus(window, cx),
        }));
        let list_focus = cx.focus_handle();
        window.focus(&list_focus, cx);
        let thread_list = thread_list(ListAlignment::Bottom, &model);
        let auto_select = {
            let m = model.read(cx);
            !m.is_loaded() && m.selected.is_none()
        };
        let images = crate::image_lru::ImageLru::new(crate::image_lru::BUDGET, cx);
        let list_scroll = UniformListScrollHandle::new();
        let conversations = cx.new(|_| ConversationList { model: model.clone(), scroll: list_scroll.clone() });
        Self {
            images,
            model,
            search,
            search_open: false,
            composer,
            outbox_edit: None,
            send_blocked_until: None,
            keyboard_nav: false,
            drafts: HashMap::new(),
            composer_conv: None,
            mention: None,
            emoji: None,
            auto_select,
            booting: auto_select,
            read_intent: None,
            thread_cache: Rc::default(),
            content_gen: std::cell::Cell::new((0, 0, 0, false)),
            mention_roster: RefCell::default(),
            thread_list,
            thread_key: None,
            list_scroll,
            conversations,
            focus: cx.focus_handle(),
            list_focus,
            palette: None,
            palette_sub: None,
            calendar,
            accounts,
            toast: None,
            toast_gen: 0,
            list_width: 380.,
            drag_origin: None,
            assistant_view,
            _subs: subs,
        }
    }

    fn restore_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.accounts.read(cx).is_open() {
            self.accounts.update(cx, |a, cx| a.refocus(window, cx));
            return;
        }
        let target = if self.palette.is_none() && self.model.read(cx).mode == Mode::Inbox { &self.list_focus } else { &self.focus };
        window.focus(target, cx);
    }

    /// Whether the chat page shows with nothing over it. Shortcuts that act on the selected
    /// chat do nothing otherwise: they would change a chat the user cannot see.
    fn reading(&self, cx: &App) -> bool {
        let m = self.model.read(cx);
        m.mode == Mode::Inbox
            && !m.outbox_open
            && self.palette.is_none()
            && !self.accounts.read(cx).is_open()
            && !crate::settings::is_open(cx)
            && !crate::shortcuts::is_open(cx)
            && !crate::media::viewer_open(cx)
    }

    /// Closes what covers the page before a shortcut goes to another page. False when an
    /// account form is open: it can hold half-typed text, so the shortcut does nothing.
    fn uncover(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.accounts.read(cx).is_open() {
            return false;
        }
        if crate::settings::is_open(cx) {
            crate::settings::close(cx);
        }
        if crate::shortcuts::is_open(cx) {
            crate::shortcuts::close(cx);
        }
        if crate::media::viewer_open(cx) {
            crate::media::close_viewer(cx);
        }
        if self.palette.is_some() {
            self.close_palette(window, cx);
        }
        self.model.update(cx, |m, cx| {
            if m.outbox_open {
                m.outbox_open = false;
                cx.notify();
            }
        });
        true
    }

    /// Runs a shortcut that goes to another page.
    fn go(&mut self, cmd: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.uncover(window, cx) {
            self.run(cmd, window, cx);
        }
    }

    fn sheet_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::settings::is_open(cx) && !crate::shortcuts::is_open(cx) && self.palette.is_none() {
            self.restore_focus(window, cx);
        }
    }

    fn swap_draft(&mut self, next: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_conv == next {
            return;
        }
        let text = self.composer.read(cx).value().to_string();
        if let Some(prev) = self.composer_conv.take() {
            if text.trim().is_empty() {
                self.drafts.remove(&prev);
            } else {
                self.drafts.insert(prev, text);
            }
        }
        let restored = next.as_ref().and_then(|id| self.drafts.remove(id)).unwrap_or_default();
        self.composer.update(cx, |s, cx| s.set_value(restored, window, cx));
        self.composer_conv = next;
        self.mention = None;
        self.emoji = None;
    }

    fn mention_people(&self, cx: &App) -> Rc<Vec<crate::mention::Person>> {
        let m = self.model.read(cx);
        let Some((conv, msgs)) = m.thread.as_ref() else { return Rc::default() };
        if conv.kind == AccountKind::Email || crate::companion::is_companion(&conv.account_id) {
            return Rc::default();
        }
        self.mention_roster.borrow_mut().get(&conv.id, msgs.len(), || {
            crate::mention::people(msgs.iter().map(|m| (m.sender_name.as_str(), m.sender_handle.as_str(), m.outbound)), usize::MAX)
        })
    }

    fn mention_choices(&self, cx: &App) -> Vec<crate::mention::Person> {
        match &self.mention {
            Some(at) => crate::mention::matching(&self.mention_people(cx), &at.query),
            None => Vec::new(),
        }
    }

    fn update_mention(&mut self, cx: &mut Context<Self>) {
        let state = self.composer.read(cx);
        let found = crate::mention::query_at(&state.value(), state.cursor());
        let next = found.and_then(|(start, query)| {
            let ix = self.mention.as_ref().filter(|m| m.start == start).map_or(0, |m| m.ix);
            let at = crate::mention::Mention { start, query, ix };
            let shown = crate::mention::matching(&self.mention_people(cx), &at.query).len();
            (shown > 0).then(|| crate::mention::Mention { ix: at.ix.min(shown - 1), ..at })
        });
        if next != self.mention {
            self.mention = next;
            cx.notify();
        }
    }

    fn move_mention(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let shown = self.mention_choices(cx).len();
        let Some(at) = self.mention.as_mut() else { return false };
        if shown == 0 {
            return false;
        }
        at.ix = if down { (at.ix + 1) % shown } else { (at.ix + shown - 1) % shown };
        cx.notify();
        true
    }

    fn pick_mention(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let choices = self.mention_choices(cx);
        let Some(at) = self.mention.take() else { return };
        let Some(person) = choices.get(ix.unwrap_or(at.ix)) else { return };
        let text = crate::mention::inserted(&person.name);
        self.composer.update(cx, |s, cx| {
            let end = s.cursor().max(at.start);
            s.set_selected_range(at.start..end, cx);
            s.replace(text, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    fn emoji_choices(&self) -> Vec<birdsong_local::EmojiMatch> {
        self.emoji.as_ref().map(|e| birdsong_local::emoji_matches(&e.query, EMOJI_SHOWN)).unwrap_or_default()
    }

    fn update_emoji(&mut self, cx: &mut Context<Self>) {
        let state = self.composer.read(cx);
        let found = if self.mention.is_some() { None } else { birdsong_local::emoji::query_at(&state.value(), state.cursor()) };
        let next = found.and_then(|(start, query)| {
            let ix = self.emoji.as_ref().filter(|e| e.start == start && e.query == query).map_or(0, |e| e.ix);
            let shown = birdsong_local::emoji_matches(&query, EMOJI_SHOWN).len();
            (shown > 0).then(|| crate::mention::Mention { start, query, ix: ix.min(shown - 1) })
        });
        if next != self.emoji {
            self.emoji = next;
            cx.notify();
        }
    }

    fn expand_shortcode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.composer.read(cx);
        let cursor = state.cursor();
        let Some((start, emoji)) = birdsong_local::emoji::closed_at(&state.value(), cursor) else { return };
        self.composer.update(cx, |s, cx| {
            s.set_selected_range(start..cursor, cx);
            s.replace(emoji, window, cx);
        });
        self.emoji = None;
        cx.notify();
    }

    fn move_emoji(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let shown = self.emoji_choices().len();
        let Some(at) = self.emoji.as_mut() else { return false };
        if shown == 0 {
            return false;
        }
        at.ix = if down { (at.ix + 1) % shown } else { (at.ix + shown - 1) % shown };
        cx.notify();
        true
    }

    fn pick_emoji(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let choices = self.emoji_choices();
        let Some(at) = self.emoji.take() else { return };
        let Some(choice) = choices.get(ix.unwrap_or(at.ix)) else { return };
        let text = format!("{} ", choice.emoji);
        self.composer.update(cx, |s, cx| {
            let end = s.cursor().max(at.start);
            s.set_selected_range(at.start..end, cx);
            s.replace(text, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    fn emoji_list(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let at = self.emoji.as_ref()?;
        let choices = self.emoji_choices();
        if choices.is_empty() {
            return None;
        }
        let selected = at.ix;
        Some(
            div()
                .id("emoji-picks")
                .w(px(280.))
                .mb(px(6.))
                .p(px(4.))
                .rounded(px(10.))
                .when(!t.dark, |d| d.shadow_lg())
                .bg(t.raised)
                .border_1()
                .border_color(t.border)
                .flex()
                .flex_col()
                .children(choices.into_iter().enumerate().map(|(ix, choice)| {
                    let on = ix == selected;
                    div()
                        .id(("emoji-pick", ix))
                        .h(px(32.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(t.selected))
                        .hover(|s| s.bg(t.hover))
                        .child(div().w(px(22.)).text_size(px(17.)).child(choice.emoji))
                        .child(div().truncate().text_size(px(13.)).text_color(t.text).child(format!(":{}:", choice.name)))
                        .on_click(cx.listener(move |this, _, window, cx| this.pick_emoji(Some(ix), window, cx)))
                })),
        )
    }

    fn mention_list(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let at = self.mention.as_ref()?;
        let choices = self.mention_choices(cx);
        if choices.is_empty() {
            return None;
        }
        let selected = at.ix;
        Some(
            div()
                .id("mentions")
                .w(px(280.))
                .mb(px(6.))
                .p(px(4.))
                .rounded(px(10.))
                .when(!t.dark, |d| d.shadow_lg())
                .bg(t.raised)
                .border_1()
                .border_color(t.border)
                .flex()
                .flex_col()
                .children(choices.into_iter().enumerate().map(|(ix, person)| {
                    let on = ix == selected;
                    div()
                        .id(("mention", ix))
                        .h(px(32.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(t.selected))
                        .hover(|s| s.bg(t.hover))
                        .child(avatar(t, &person.name, &person.handle, 20., None))
                        .child(div().truncate().font_weight(FontWeight::MEDIUM).text_color(t.text).child(person.name))
                        .on_click(cx.listener(move |this, _, window, cx| this.pick_mention(Some(ix), window, cx)))
                })),
        )
    }

    fn mark_read_if_intended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        let current = self.model.read(cx).selected_conversation().map(|c| c.id.clone());
        if current.is_some() && self.read_intent == current {
            self.read_intent = None;
            self.model.update(cx, |m, _| m.mark_read_if_needed());
        }
    }

    fn archive(&mut self, cx: &mut Context<Self>) {
        let before = self.model.read(cx).selected.clone();
        self.auto_select = true;
        self.model.update(cx, |m, cx| m.toggle_archived(cx));
        if self.model.read(cx).selected == before {
            self.auto_select = false;
        }
    }

    fn step_chat(&mut self, offset: isize, from_keys: bool, cx: &mut Context<Self>) {
        let moves = {
            let m = self.model.read(cx);
            let ids: Vec<&str> = if m.is_searching() {
                m.hits.iter().map(|h| h.message.conversation_id.as_str()).collect()
            } else {
                m.items.iter().map(|i| i.conversation.id.as_str()).collect()
            };
            match m.selected.as_deref().and_then(|s| ids.iter().position(|i| *i == s)) {
                Some(i) => (i as isize + offset).clamp(0, ids.len() as isize - 1) as usize != i,
                None => !ids.is_empty(),
            }
        };
        if !moves {
            return;
        }
        self.keyboard_nav = from_keys;
        self.model.update(cx, |m, cx| m.select_adjacent(offset, cx));
    }

    fn sync_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let m = self.model.read(cx);
        let key = m.thread.as_ref().map(|(c, msgs)| {
            (c.id.clone(), msgs.first().map(|x| x.id.clone()), msgs.len(), m.pending_for(&c.id).count())
        });
        if key == self.thread_key {
            return;
        }
        let same_conv = matches!((&key, &self.thread_key), (Some(a), Some(b)) if a.0 == b.0);
        let count = key.as_ref().map_or(0, |k| k.2 + k.3);
        // A mail thread opens at the top of its first unread mail, or of the newest.
        let mail = m.thread.as_ref().filter(|(c, _)| c.kind == AccountKind::Email);
        let is_mail = mail.is_some();
        let start = mail.map(|(_, msgs)| msgs.iter().position(|x| !x.read && !x.outbound).unwrap_or(msgs.len().saturating_sub(1)));
        // How many older messages now sit in front of the ones laid out before:
        // zero when the first message is unchanged, None when the old first
        // message is gone and nothing lines up any more.
        let prepended = match (&key, &self.thread_key, m.thread.as_ref()) {
            (Some(new), Some(old), _) if same_conv && new.1 == old.1 => Some(0),
            (Some(_), Some((_, Some(first), ..)), Some((_, msgs))) if same_conv => msgs.iter().position(|x| &x.id == first),
            _ => None,
        };
        if let (Some(added), Some((_, _, sent, _)), Some((_, _, old_sent, old_pending))) = (prepended, &key, &self.thread_key) {
            if added > 0 {
                // Splicing in front shifts the list's scroll anchor along with
                // the items, so the reader stays on the message they were on.
                // The old first message gains a neighbour above, which can drop
                // its day header or tighten its spacing: measure it again.
                self.thread_list.splice(0..0, added);
                self.thread_list.remeasure_items(added..added + 1);
                self.thread_cache.borrow_mut().shift(added);
            }
            // Everything after the messages both states share is re-laid out: a
            // pending bubble turning into the real message changes the tail.
            let old_sent = old_sent + added;
            let keep = (*sent).min(old_sent);
            let old = old_sent + old_pending;
            if count >= keep {
                self.thread_list.splice(keep..old, count - keep);
                self.thread_cache.borrow_mut().forget_from(keep);
            } else {
                self.thread_list.reset(count);
                self.thread_cache.borrow_mut().forget_from(0);
            }
        } else {
            self.thread_list.reset(count);
            self.thread_cache.borrow_mut().clear();
        }
        let sent = |k: &Option<ThreadKey>| k.as_ref().map_or(0, |k| k.2 + k.3);
        if !same_conv {
            let alignment = if is_mail { ListAlignment::Top } else { ListAlignment::Bottom };
            self.thread_list = thread_list(alignment, &self.model);
            self.thread_list.reset(count);
            if let Some(item_ix) = start.filter(|ix| *ix > 0) {
                self.thread_list.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
            }
        } else if is_mail && prepended == Some(0) && sent(&key) > sent(&self.thread_key) && key.as_ref().map(|k| k.3) > self.thread_key.as_ref().map(|k| k.3) {
            // A reply that you send shows at the end.
            self.thread_list.scroll_to_end();
        }
        self.thread_key = key;
        if !same_conv {
            self.mark_read_if_intended(window, cx);
        }
    }

    fn reveal_selection(&mut self, cx: &mut Context<Self>) {
        let m = self.model.read(cx);
        if let Some(sel) = &m.selected
            && let Some(ix) = m.items.iter().position(|i| &i.conversation.id == sel)
        {
            self.list_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            // The scroll is applied when the list lays out, and a cached list only
            // does that when it is notified.
            self.conversations.update(cx, |_, cx| cx.notify());
        }
    }

    fn show_toast(&mut self, text: String, cx: &mut Context<Self>) {
        self.toast_gen += 1;
        let generation = self.toast_gen;
        self.toast = Some((text, generation));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1600)).await;
            let _ = this.update(cx, |w, cx| {
                if w.toast.as_ref().is_some_and(|t| t.1 == generation) {
                    w.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.composer.read(cx).value().trim().to_string();
        if !self.model.read(cx).attachments.is_empty() {
            self.composer.update(cx, |s, cx| s.set_value("", window, cx));
            self.model.update(cx, |m, cx| m.send_attachments(body, cx));
            return;
        }
        if body.is_empty() {
            return;
        }
        self.composer.update(cx, |s, cx| s.set_value("", window, cx));
        if crate::assistant::ask_from_composer(&self.model, &body, cx) {
            return;
        }
        self.model.update(cx, |m, cx| m.send(body, cx));
    }

    fn open_palette(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        let same = self.palette.as_ref().is_some_and(|open| open.read(cx).scope() == scope);
        if !self.uncover(window, cx) || same {
            return;
        }
        let model = self.model.clone();
        let palette = cx.new(|cx| Palette::new(model, scope, window, cx));
        self.palette_sub = Some(cx.subscribe_in(&palette, window, |this, _, ev: &PaletteEvent, window, cx| match ev {
            PaletteEvent::Dismiss => this.close_palette(window, cx),
            PaletteEvent::Run(cmd) => {
                this.close_palette(window, cx);
                this.run(cmd.clone(), window, cx);
            }
        }));
        self.palette = Some(palette);
        cx.notify();
    }

    #[cfg(feature = "snapshot")]
    pub fn toggle_palette_for_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(Scope::All, window, cx);
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        self.palette_sub = None;
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn run(&mut self, cmd: Command, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            Command::Open(id) => {
                self.model.update(cx, |m, cx| {
                    m.mode = Mode::Inbox;
                    m.select(&id, cx);
                });
                self.composer.update(cx, |s, cx| s.focus(window, cx));
            }
            Command::OpenChat(id) => {
                self.model.update(cx, |m, cx| m.open_conversation(&id, cx));
                self.composer.update(cx, |s, cx| s.focus(window, cx));
            }
            Command::OpenSession(id) => crate::assistant::open_session(&self.model, &id, cx),
            Command::View(v) => self.model.update(cx, |m, cx| m.show_view(v, cx)),
            Command::Space(s) => self.model.update(cx, |m, cx| m.set_space(s, cx)),
            Command::Filter(f) => self.model.update(cx, |m, cx| m.set_filter(f, cx)),
            Command::Approvals => self.model.update(cx, |m, cx| {
                m.outbox_open = true;
                m.load_outbox(cx);
                cx.notify();
            }),
            Command::ToggleSidebar => self.model.update(cx, |m, cx| {
                m.sidebar_hidden = !m.sidebar_hidden;
                cx.notify();
            }),
            Command::Archive => self.archive(cx),
            Command::ToggleRead => self.model.update(cx, |m, cx| m.toggle_read(cx)),
            Command::Mute => self.model.update(cx, |m, cx| m.toggle_muted(cx)),
            Command::Calendar => self.open_calendar(cx),
            Command::NewAsk => crate::assistant::new_ask(&self.model, cx),
            Command::Search => {
                // The field is in the sidebar. While it is not drawn, typing would reach
                // the single-key shortcuts instead: E archives.
                self.model.update(cx, |m, cx| {
                    m.mode = Mode::Inbox;
                    m.sidebar_hidden = false;
                    cx.notify();
                });
                self.search_open = true;
                self.search.update(cx, |s, cx| s.focus(window, cx));
                cx.notify();
            }
            Command::Accounts => self.accounts.update(cx, |a, cx| a.open_accounts(window, cx)),
            Command::Connect => self.accounts.update(cx, |a, cx| a.show_onboarding(crate::onboarding::CONNECT, window, cx)),
            Command::Shortcuts => crate::shortcuts::open(cx),
            Command::Summarize => crate::assistant::toggle_summary(&self.model, cx),
            Command::SuggestReply => crate::assistant::suggest_reply(&self.model, cx),
            Command::Ask(q) => crate::assistant::ask(&self.model, &q, cx),
        }
    }

    pub fn open_calendar(&mut self, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            m.mode = Mode::Calendar;
            cx.notify();
        });
        self.calendar.update(cx, |c, cx| c.load(cx));
    }

    fn cycle_section(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        const KEYS: [&str; 7] = ["new", "inbox", "chats", "mail", "drafts", "archived", "calendar"];
        let m = self.model.read(cx);
        let current = match (m.outbox_open, m.mode, m.filter, m.view) {
            (true, ..) => "drafts",
            (_, Mode::Assistant, ..) => "new",
            (_, Mode::Calendar, ..) => "calendar",
            (_, _, FeedFilter::Archived, _) => "archived",
            (.., View::Chats) => "chats",
            (.., View::Mail) => "mail",
            _ => "inbox",
        };
        let index = KEYS.iter().position(|k| *k == current).unwrap_or(1) as isize;
        let Some(&next) = KEYS.get((index + offset).clamp(0, KEYS.len() as isize - 1) as usize) else { return };
        if next == current {
            return;
        }
        if !self.uncover(window, cx) {
            return;
        }
        match next {
            "new" => self.run(Command::NewAsk, window, cx),
            "chats" => self.run(Command::View(View::Chats), window, cx),
            "mail" => self.run(Command::View(View::Mail), window, cx),
            "drafts" => self.run(Command::Approvals, window, cx),
            "archived" => self.run(Command::Filter(FeedFilter::Archived), window, cx),
            "calendar" => self.open_calendar(cx),
            _ => self.run(Command::View(View::Inbox), window, cx),
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.accounts.update(cx, |a, cx| a.dismiss(window, cx)) {
            return;
        }
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        if self.model.update(cx, |m, cx| !m.outbox_open && m.cancel_reply(cx)) {
            return;
        }
        let handled = self.model.update(cx, |m, cx| {
            if m.outbox_open {
                m.outbox_open = false;
            } else if m.error.is_some() {
                m.error = None;
            } else {
                return false;
            }
            cx.notify();
            true
        });
        if !handled && (self.search_open || self.model.read(cx).is_searching()) {
            self.search_open = false;
            self.search.update(cx, |s, cx| s.set_value("", window, cx));
            self.model.update(cx, |m, cx| m.set_search(String::new(), cx));
        }
        self.restore_focus(window, cx);
    }
}

/// What the window shows, for the windowless tests.
#[cfg(all(test, feature = "snapshot"))]
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub palette: Option<Scope>,
    pub search_open: bool,
    pub search: String,
    pub composer: String,
    pub focus: Vec<String>,
}

#[cfg(all(test, feature = "snapshot"))]
impl Workspace {
    pub fn shown(&self, window: &Window, cx: &App) -> Shown {
        Shown {
            palette: self.palette.as_ref().map(|p| p.read(cx).scope()),
            search_open: self.search_open,
            search: self.search.read(cx).value().to_string(),
            composer: self.composer.read(cx).value().to_string(),
            focus: window.context_stack().iter().filter_map(|c| c.primary().map(|e| e.key.to_string())).collect(),
        }
    }
}

#[cfg(feature = "bench")]
impl Workspace {
    pub(crate) fn bench_focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Scrolls the open thread as a scroll-wheel event would.
    pub(crate) fn bench_scroll(&mut self, dy: Pixels, cx: &mut Context<Self>) {
        self.thread_list.scroll_by(dy);
        cx.notify();
    }
}

/// Chats sit at the bottom, like in every chat app. Mail reads from its top.
fn thread_list(alignment: ListAlignment, model: &Entity<Model>) -> ListState {
    let list = ListState::new(0, alignment, px(800.));
    let weak = model.downgrade();
    list.set_scroll_handler(move |ev, _, cx| {
        if ev.visible_range.start < OLDER_MARGIN {
            let _ = weak.update(cx, |m, cx| m.load_older(cx));
        }
    });
    list
}

/// A free file name for a pasted image. Two images pasted in the same second
/// get "Pasted image … 2", "… 3" and so on, so one does not overwrite the other.
fn paste_path(dir: &std::path::Path, stamp: &str, ext: &str, taken: impl Fn(&std::path::Path) -> bool) -> std::path::PathBuf {
    let first = dir.join(format!("Pasted image {stamp}.{ext}"));
    if !taken(&first) {
        return first;
    }
    (2u32..)
        .map(|n| dir.join(format!("Pasted image {stamp} {n}.{ext}")))
        .find(|p| !taken(p))
        .unwrap_or(first)
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "bench")]
        crate::bench::mark_frame();
        let t = Theme::get(cx);
        let m = self.model.read(cx);
        let sidebar_hidden = m.sidebar_hidden;
        let outbox_open = m.outbox_open;
        let error = m.error.clone();
        let body = match m.mode {
            Mode::Inbox => self.render_inbox(&t, window, cx).into_any_element(),
            Mode::Calendar => self.calendar.clone().into_any_element(),
            Mode::Assistant => self.assistant_view.clone().into_any_element(),
        };
        div()
            .image_cache(self.images.clone())
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .bg(t.sidebar)
            .text_color(t.text)
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .on_action(|_: &crate::CloseWindow, w: &mut Window, _: &mut App| w.remove_window())
            .on_action(cx.listener(|this, _: &OpenPalette, w, cx| this.open_palette(Scope::All, w, cx)))
            .on_action(cx.listener(|this, _: &ChatSwitcher, w, cx| this.open_palette(Scope::Chats, w, cx)))
            .on_action(cx.listener(|this, _: &AgentSwitcher, w, cx| this.open_palette(Scope::Agent, w, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, w, cx| this.go(Command::Search, w, cx)))
            .on_action(cx.listener(|this, _: &NextChat, _, cx| if this.reading(cx) { this.step_chat(1, true, cx) }))
            .on_action(cx.listener(|this, _: &OpenNextChat, _, cx| if this.reading(cx) { this.step_chat(1, false, cx) }))
            .on_action(cx.listener(|this, _: &OpenPrevChat, _, cx| if this.reading(cx) { this.step_chat(-1, false, cx) }))
            .on_action(cx.listener(|this, _: &PrevChat, _, cx| if this.reading(cx) { this.step_chat(-1, true, cx) }))
            .on_action(cx.listener(|this, _: &Archive, _, cx| if this.reading(cx) { this.archive(cx) }))
            .on_action(cx.listener(|this, _: &ToggleRead, _, cx| if this.reading(cx) { this.model.update(cx, |m, cx| m.toggle_read(cx)) }))
            .on_action(cx.listener(|this, _: &Mute, _, cx| if this.reading(cx) { this.model.update(cx, |m, cx| m.toggle_muted(cx)) }))
            .on_action(cx.listener(|this, _: &Reply, w, cx| if this.reading(cx) { this.composer.update(cx, |s, cx| s.focus(w, cx)) }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, w, cx| this.go(Command::ToggleSidebar, w, cx)))
            .on_action(cx.listener(|this, _: &OpenApprovals, w, cx| this.go(Command::Approvals, w, cx)))
            .on_action(cx.listener(|this, _: &GoInbox, w, cx| this.go(Command::View(View::Inbox), w, cx)))
            .on_action(cx.listener(|this, _: &GoChats, w, cx| this.go(Command::View(View::Chats), w, cx)))
            .on_action(cx.listener(|this, _: &GoMail, w, cx| this.go(Command::View(View::Mail), w, cx)))
            .on_action(cx.listener(|this, _: &ShowArchived, w, cx| this.go(Command::Filter(FeedFilter::Archived), w, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, w, cx| this.dismiss(w, cx)))
            .on_action(cx.listener(|this, _: &GoCalendar, w, cx| this.go(Command::Calendar, w, cx)))
            .on_action(cx.listener(|this, _: &crate::keymap::NextSection, w, cx| this.cycle_section(1, w, cx)))
            .on_action(cx.listener(|this, _: &crate::keymap::PrevSection, w, cx| this.cycle_section(-1, w, cx)))
            .on_action(cx.listener(|this, _: &crate::assistant::NewAsk, w, cx| this.go(Command::NewAsk, w, cx)))
            .on_action(cx.listener(|this, _: &crate::assistant::Summarize, w, cx| if this.reading(cx) { this.run(Command::Summarize, w, cx) }))
            .on_action(cx.listener(|this, _: &crate::assistant::SuggestReply, w, cx| if this.reading(cx) { this.run(Command::SuggestReply, w, cx) }))
            .on_action(cx.listener(|this, _: &crate::keymap::GoAssistant, w, cx| {
                if this.uncover(w, cx) {
                    this.model.update(cx, |m, cx| {
                        m.mode = Mode::Assistant;
                        cx.notify();
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &OpenAccounts, w, cx| this.go(Command::Accounts, w, cx)))
            .on_action(cx.listener(|this, _: &crate::settings::OpenSettings, w, cx| {
                if this.uncover(w, cx) {
                    crate::settings::open(this.model.clone(), crate::settings::Section::General, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &crate::keymap::ShowShortcuts, w, cx| {
                let open = crate::shortcuts::is_open(cx);
                if this.uncover(w, cx) && !open {
                    crate::shortcuts::open(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowOnboarding, w, cx| {
                if this.uncover(w, cx) {
                    this.accounts.update(cx, |a, cx| a.show_onboarding(crate::onboarding::WELCOME, w, cx));
                }
            }))
            .when(!sidebar_hidden, |d| d.child(self.render_sidebar(&t, cx)))
            // The content sits on one inset panel; the window around it is the sidebar color.
            .child(
                div().flex_1().h_full().min_w_0().p(px(PANEL_INSET)).when(!sidebar_hidden, |d| d.pl_0()).child(
                    div()
                        .size_full()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(t.border)
                        .bg(t.page)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .children(self.disk_access_banner(&t, cx))
                        .child(div().flex_1().min_h_0().child(body)),
                ),
            )
            .when(outbox_open, |d| d.child(self.render_outbox(&t, window, cx)))
            .when_some(self.palette.clone(), |d, p| {
                d.child(
                    div()
                        .id("scrim")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(t.scrim)
                        .on_click(cx.listener(|this, _, w, cx| this.close_palette(w, cx)))
                        .flex()
                        .justify_center()
                        .pt(px(crate::palette::TOP))
                        .child(div().id("palette-wrap").on_click(|_, _, cx| cx.stop_propagation()).child(p)),
                )
            })
            .child(self.accounts.clone())
            .children(crate::media::viewer_overlay(cx))
            .children(crate::shortcuts::overlay(cx))
            .children(crate::settings::overlay(cx))
            .when(error.is_some() || self.toast.is_some(), |d| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(18.))
                        .left_0()
                        .right_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.))
                        .children(self.toast.clone().map(|(text, _)| self.render_banner(&t, text, false, cx)))
                        .children(error.map(|e| self.render_banner(&t, e, true, cx))),
                )
            })
            .when(self.drag_origin.is_some(), |d| d.child(self.drag_tracker(window, cx)))
    }
}

impl Workspace {
    fn drag_tracker(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = crate::zoom::unscale(window.viewport_size().width.to_f64() as f32);
        let sidebar = if self.model.read(cx).sidebar_hidden { 0. } else { 240. };
        let upper = (viewport - sidebar - 420.).clamp(280., 560.);
        let entity = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.set_window_cursor_style(CursorStyle::ResizeColumn);
                let moved = entity.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let _ = moved.update(cx, |this, cx| {
                        let Some((x0, w0)) = this.drag_origin else { return };
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.drag_origin = None;
                        } else {
                            this.list_width = (w0 + crate::zoom::unscale(ev.position.x.to_f64() as f32) - x0).clamp(280., upper);
                        }
                        cx.notify();
                    });
                });
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                        return;
                    }
                    let _ = entity.update(cx, |this, cx| {
                        this.drag_origin = None;
                        cx.notify();
                    });
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// Stays until Full Disk Access is back on; `Model::watch_disk_access` clears it.
    fn disk_access_banner(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let missing = &self.model.read(cx).disk_access_missing;
        if missing.is_empty() {
            return None;
        }
        let text = format!("{} can't update: Full Disk Access is off for Birdsong.", missing.join(" and "));
        Some(
            div()
                .id("disk-access-banner")
                .flex_none()
                .px(px(14.))
                .py(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .bg(t.destructive.opacity(0.12))
                .border_b_1()
                .border_color(t.destructive.opacity(0.3))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(t.text).child(text))
                .child(
                    div()
                        .id("disk-access-open")
                        .px(px(10.))
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .rounded(px(6.))
                        .bg(t.primary)
                        .text_color(t.primary_fg)
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .child("Open Settings")
                        .on_click(|_, _, cx| cx.open_url(birdsong_local::disk_access::SETTINGS_URL)),
                ),
        )
    }

    fn render_banner(&self, t: &Theme, text: String, error: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex().justify_center().child(
            div()
                .id(if error { "banner-error" } else { "banner-toast" })
                .px(px(14.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(if error { t.destructive } else { t.primary })
                // The dark destructive red is light, so it takes dark text.
                .text_color(if !error { t.primary_fg } else if t.dark { t.page } else { gpui_kit::white() })
                .text_size(px(12.5))
                .shadow_lg()
                .max_w(px(520.))
                .child(text)
                .when(error, |d| {
                    d.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                        this.model.update(cx, |m, cx| {
                            m.error = None;
                            cx.notify();
                        })
                    }))
                }),
        )
    }

    fn render_sidebar(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let m = self.model.read(cx);
        let (_, failing) = m.live_summary();
        let keys = cx.try_global::<crate::keymap::KeyBindings>();
        let hint = |a: crate::keymap::ShortcutAction| keys.and_then(|k| k.hint(a));
        // The Birdsong row has its own highlight; while its chat is open, the feed row stays plain.
        let companion_open = m.companion.as_ref().is_some_and(|(id, _)| m.selected.as_deref() == Some(id.as_str()));
        let views: Vec<(View, bool, usize)> = View::ALL.into_iter().map(|v| (v, m.showing(v) && !companion_open, m.view_unread(v))).collect();
        let pending = m.pending_outbox().count();
        let accounts: Vec<(String, String, String)> =
            m.statuses.iter().filter(|s| m.in_space(&s.account.id)).map(|s| (s.account.id.clone(), s.account.label.clone(), s.account.color_hex.clone())).collect();
        let space = m.has_spaces().then_some(m.space);
        let account_filter = m.account_filter.clone();
        let searching = self.search_open || !m.search.is_empty();
        let search_tip = with_key("Search", hint(crate::keymap::ShortcutAction::Search));
        let model = self.model.clone();
        let workspace = cx.entity().downgrade();
        let new_ask_tip = with_key("New ask", hint(crate::keymap::ShortcutAction::NewAsk));
        // A nav row: icon, label, then a count that gives way to the row's key while hovered.
        let row = |id: &'static str, icon: &'static str, label: SharedString, on: bool, trailing: Option<AnyElement>, key: Option<String>| {
            let group = SharedString::new_static(id);
            let slot = match (trailing, key) {
                (Some(trail), Some(key)) => Some(
                    div()
                        .flex_none()
                        .relative()
                        .flex()
                        .items_center()
                        .child(div().group_hover(group.clone(), |s| s.invisible()).child(trail))
                        .child(div().absolute().right_0().invisible().group_hover(group.clone(), |s| s.visible()).child(kbd(t, key)))
                        .into_any_element(),
                ),
                (Some(trail), None) => Some(trail),
                (None, Some(key)) => Some(div().flex_none().invisible().group_hover(group.clone(), |s| s.visible()).child(kbd(t, key)).into_any_element()),
                (None, None) => None,
            };
            crate::components::with_a11y(div().id(id), t, label.clone())
                .aria_selected(on)
                .group(group)
                .h(px(28.))
                .flex_none()
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(6.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if on { t.text } else { t.text2 })
                .when(on, |d| d.bg(t.nav_active))
                .when(!on, |d| d.hover(|s| s.bg(t.nav_hover)))
                .cursor_pointer()
                .child(svg().path(format!("icons/{icon}.svg")).flex_none().size(px(15.)).text_color(if on { t.text } else { t.text3 }))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .children(slot)
        };
        let count = |n: usize| {
            div().flex_none().text_size(px(11.5)).font_weight(FontWeight::NORMAL).text_color(t.text3).child(n.to_string()).into_any_element()
        };
        div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .flex_none()
            .px(px(8.))
            .pb(px(8.))
            .gap(px(1.))
            .child(
                div()
                    .h(px(38.))
                    .flex_none()
                    .window_control_area(WindowControlArea::Drag)
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(2.))
                    .when(!searching, |d| {
                        d.child(icon_button(t, "nav-search", "search", "Search", search_tip, cx.listener(|this, _, w, cx| this.run(Command::Search, w, cx))))
                    })
                    .child(icon_button(t, "nav-new-ask", "square-pen", "New ask", new_ask_tip, cx.listener(|this, _, w, cx| this.run(Command::NewAsk, w, cx))))
                    .child(icon_button(t, "hide-sidebar", "panel-left", "Hide sidebar", "Hide sidebar", cx.listener(|this, _, w, cx| this.run(Command::ToggleSidebar, w, cx)))),
            )
            .when(searching, |d| {
                d.child(div().mb(px(8.)).flex_none().child(
                    Input::new(&self.search).small().cleanable(true).aria_label("Search").prefix(svg().path("icons/search.svg").size(px(14.)).text_color(t.text3)),
                ))
            })
            .when_some(space, |d, current| {
                let choice = |id: &'static str, text: &'static str, s: Option<Space>| {
                    crate::accounts::segment(t, id, text, format!("Show {} accounts", text.to_lowercase()), s == current)
                        .flex_1()
                        .on_click(cx.listener(move |this, _, w, cx| this.run(Command::Space(s), w, cx)))
                };
                d.child(
                    div()
                        .mb(px(8.))
                        .p(px(2.))
                        .flex_none()
                        .flex()
                        .rounded(px(7.))
                        .bg(t.nav_hover)
                        .child(choice("space-all", "All", None))
                        .child(choice("space-personal", "Personal", Some(Space::Personal)))
                        .child(choice("space-work", "Work", Some(Space::Work))),
                )
            })
            .children(views.into_iter().map(|(v, on, n)| {
                let (id, key) = match v {
                    View::Inbox => ("nav-inbox", crate::keymap::ShortcutAction::Inbox),
                    View::Chats => ("nav-chats", crate::keymap::ShortcutAction::Chats),
                    View::Mail => ("nav-mail", crate::keymap::ShortcutAction::Mail),
                };
                row(id, v.icon(), v.name().into(), on, (n > 0).then(|| count(n)), hint(key))
                    .on_click(cx.listener(move |this, _, w, cx| this.run(Command::View(v), w, cx)))
            }))
            .child(div().h(px(9.)).flex_none())
            .children(m.companion.clone().map(|(id, unread)| {
                let on = m.mode == Mode::Inbox && m.selected.as_deref() == Some(id.as_str());
                row("nav-birdsong", "feather", "Birdsong".into(), on, (unread > 0).then(|| count(unread as usize)), None)
                    .on_click(cx.listener(move |this, _, w, cx| this.run(Command::OpenChat(id.clone()), w, cx)))
            }))
            .child(
                row(
                    "nav-drafts",
                    "pen-line",
                    "Drafts to approve".into(),
                    false,
                    (pending > 0).then(|| count(pending)),
                    hint(crate::keymap::ShortcutAction::Approvals),
                )
                .on_click(cx.listener(|this, _, w, cx| this.run(Command::Approvals, w, cx))),
            )
            .child(
                row(
                    "nav-archive",
                    "archive",
                    "Archive".into(),
                    m.mode == Mode::Inbox && m.filter == FeedFilter::Archived && !companion_open,
                    None,
                    hint(crate::keymap::ShortcutAction::Archived),
                )
                .on_click(cx.listener(|this, _, w, cx| this.run(Command::Filter(FeedFilter::Archived), w, cx))),
            )
            .child(
                row(
                    "nav-calendar",
                    "calendar",
                    "Calendar".into(),
                    m.mode == Mode::Calendar,
                    self.calendar.read(cx).next_event_label().map(|n| {
                        div().flex_none().text_size(px(11.5)).font_weight(FontWeight::NORMAL).text_color(t.text3).child(n).into_any_element()
                    }),
                    hint(crate::keymap::ShortcutAction::Calendar),
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_calendar(cx))),
            )
            // It fills the space down to the accounts row, and scrolls when it needs more.
            .child(crate::assistant::sidebar_history(&self.model, t, cx))
            .child({
                // One row for every account: the dots, then what the feed is filtered to.
                let current = account_filter.as_ref().and_then(|id| accounts.iter().find(|a| &a.0 == id));
                let label: SharedString = match current {
                    Some((_, label, _)) => label.clone().into(),
                    None if accounts.len() == 1 => "1 account".into(),
                    None => format!("{} accounts", accounts.len()).into(),
                };
                let dots: Vec<String> = match current {
                    Some((_, _, color)) => vec![color.clone()],
                    None => accounts.iter().take(5).map(|a| a.2.clone()).collect(),
                };
                let filtered = current.is_some();
                Button::new("accounts-menu")
                    .ghost()
                    .small()
                    .w_full()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(12.))
                            .text_color(if filtered { t.text } else { t.text3 })
                            .child(div().flex_none().flex().items_center().gap(px(3.)).children(dots.iter().map(|c| div().size(px(8.)).rounded_full().bg(hex(c)))))
                            .child(div().flex_1().min_w_0().truncate().text_left().child(label))
                            .child(svg().path("icons/chevron-down.svg").flex_none().size(px(13.)).text_color(t.text4)),
                    )
                    .dropdown_menu(move |mut menu, _, _| {
                        let pick = |label: String, id: Option<String>, on: bool| {
                            let model = model.clone();
                            PopupMenuItem::new(label).checked(on).on_click(move |_, _, cx| {
                                let id = id.clone();
                                model.update(cx, |m, cx| m.set_account_filter(id, cx))
                            })
                        };
                        menu = menu.item(pick("All accounts".into(), None, account_filter.is_none()));
                        for (id, label, _) in &accounts {
                            menu = menu.item(pick(label.clone(), Some(id.clone()), account_filter.as_deref() == Some(id.as_str())));
                        }
                        let workspace = workspace.clone();
                        menu.separator().item(PopupMenuItem::new("Manage accounts…").on_click(move |_, w, cx| {
                            let _ = workspace.update(cx, |this, cx| this.accounts.update(cx, |a, cx| a.open_accounts(w, cx)));
                        }))
                    })
            })
            .children((failing > 0).then(|| {
                div()
                    .id("sources-status")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, w, cx| this.accounts.update(cx, |a, cx| a.open_accounts(w, cx))))
                    .h(px(30.))
                    .flex_none()
                    .px(px(8.))
                    .rounded(px(6.))
                    .hover(|s| s.bg(t.nav_hover))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .text_color(t.destructive)
                    .child(svg().path("icons/circle-alert.svg").flex_none().size(px(15.)).text_color(t.destructive))
                    .child(div().flex_1().min_w_0().truncate().child(format!("{failing} need attention")))
            }))
    }

    fn render_inbox(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = crate::zoom::unscale(window.viewport_size().width.to_f64() as f32);
        let panel = viewport - self.panel_offset(cx);
        let upper = (panel - 420.).clamp(280., 560.);
        let width = self.list_width.clamp(280., upper);
        div()
            .size_full()
            .flex()
            .child(self.render_list(t, width, cx))
            .child(self.render_handle(t, width, cx))
            .child(self.render_thread(t, panel - width - 1., cx))
    }

    /// The width the window gives to everything but the content panel: the sidebar (or
    /// the left inset), the right inset and the panel's border.
    fn panel_offset(&self, cx: &App) -> f32 {
        let left = if self.model.read(cx).sidebar_hidden { PANEL_INSET } else { SIDEBAR_WIDTH };
        left + PANEL_INSET + 2.
    }

    fn more_menu(&self, m: MoreMenu, cx: &Context<Self>) -> impl IntoElement {
        let model = self.model.clone();
        let workspace = cx.entity().downgrade();
        Button::new("tb-more")
            .ghost()
            .small()
            .icon(Icon::empty().path("icons/ellipsis.svg"))
            .tooltip("More")
            .dropdown_menu(move |mut menu, _, _| {
                let item = |label: &'static str, f: fn(&Entity<Model>, &mut App)| {
                    let model = model.clone();
                    PopupMenuItem::new(label).on_click(move |_, _, cx| f(&model, cx))
                };
                if m.assist {
                    menu = menu.item(item("Summarize", crate::assistant::toggle_summary));
                    if m.suggest {
                        menu = menu.item(item("Suggest a reply", crate::assistant::suggest_reply));
                    }
                    menu = menu.separator();
                }
                menu = menu.item(item(if m.unread { "Mark read" } else { "Mark unread" }, |m, cx| m.update(cx, |m, cx| m.toggle_read(cx))));
                if m.archive {
                    menu = menu.item(PopupMenuItem::new(if m.archived { "Move to Inbox" } else { "Archive" }).on_click({
                        let workspace = workspace.clone();
                        move |_, _, cx| {
                            let _ = workspace.update(cx, |w, cx| w.archive(cx));
                        }
                    }));
                }
                menu.item(item(if m.muted { "Unmute" } else { "Mute" }, |m, cx| m.update(cx, |m, cx| m.toggle_muted(cx))))
            })
    }

    /// The list pane's header: the view's name and a quiet count, as "Inbox · 4 unread".
    fn render_list_header(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let m = self.model.read(cx);
        let heading = m.list_heading();
        let quiet_count = m.list_count();
        // With the sidebar hidden, the traffic lights sit over this header.
        let pad = if m.sidebar_hidden { 76. } else { 16. };
        div()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .pl(px(pad))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(t.divider)
            .window_control_area(WindowControlArea::Drag)
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child(heading))
            .children(quiet_count.map(|w| div().text_size(px(12.)).text_color(t.text3).child(w)))
            .when(m.sidebar_hidden, |d| {
                d.child(div().flex_1()).child(icon_button(t, "show-sidebar", "panel-left", "Show sidebar", "Show sidebar", cx.listener(
                    |this, _, w, cx| this.run(Command::ToggleSidebar, w, cx),
                )))
            })
    }

    /// The thread pane's header: who it is with and where, then the actions with their keys.
    /// Narrow panes drop the labels first, then fold the rest into a menu.
    fn render_thread_header(&self, t: &Theme, thread_width: f32, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let m = self.model.read(cx);
        let c = m.selected_conversation()?;
        let info = m.source_info(c);
        let people = m.participants_line(c);
        // Mail shows the subject, as the list row does, with the account and the people under it.
        let subtitle = [info.name.clone(), people.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let title = if !info.title.trim().is_empty() {
            info.title.clone()
        } else if !people.is_empty() {
            people
        } else {
            info.name.clone()
        };
        let faces: Vec<(String, String)> = match m.thread.as_ref().filter(|(t, _)| t.id == c.id) {
            Some((_, msgs)) => crate::mention::people(msgs.iter().map(|m| (m.sender_name.as_str(), m.sender_handle.as_str(), m.outbound)), 3)
                .into_iter()
                .map(|p| (p.handle, p.name))
                .collect(),
            None => m.items.iter().find(|i| i.conversation.id == c.id).map(|i| i.faces.clone()).unwrap_or_default(),
        };
        let (unread, archived, muted) = (c.unread_count > 0, c.archived, c.muted);
        let companion = crate::companion::is_companion(&c.account_id);
        let external_id = c.external_id.clone();
        let keys = cx.try_global::<crate::keymap::KeyBindings>();
        let hint = |a: crate::keymap::ShortcutAction| keys.and_then(|k| k.hint(a));
        let suggest = info.glyph != "@" && !companion;
        let room = thread_width - 16. - 8. - 26. - 10. - TITLE_MIN;
        let icons = room >= 3. * TOOL_SLOT + if companion { 0. } else if suggest { 2. * TOOL_SLOT } else { TOOL_SLOT };
        let pad = if m.sidebar_hidden && m.mode != Mode::Inbox { 76. } else { 16. };
        Some(
            div()
                .h(px(HEADER_HEIGHT))
                .flex_none()
                .pl(px(pad))
                .pr(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .border_b_1()
                .border_color(t.divider)
                .window_control_area(WindowControlArea::Drag)
                .child(crate::avatar::chat_avatar(t, &info.title, &external_id, &faces, 26., None))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(13.5)).line_height(px(17.)).font_weight(FontWeight::SEMIBOLD).truncate().child(title))
                        .child(div().text_size(px(11.5)).line_height(px(15.)).text_color(t.text3).truncate().child(subtitle)),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .when(icons && !companion, |d| {
                            d.child(tool_button(t, "tb-summarize", with_key("Summarize", hint(crate::keymap::ShortcutAction::Summarize)), "text-align-start", cx.listener(
                                |this, _, _, cx| crate::assistant::toggle_summary(&this.model, cx),
                            )))
                            .when(suggest, |d| {
                                d.child(tool_button(t, "tb-suggest", with_key("Suggest a reply", hint(crate::keymap::ShortcutAction::SuggestReply)), "sparkles", cx.listener(
                                    |this, _, _, cx| crate::assistant::suggest_reply(&this.model, cx),
                                )))
                            })
                        })
                        .when(icons, |d| {
                            d.child(tool_button(t, "tb-archive", if archived { "Move to Inbox" } else { "Archive" }, if archived { "inbox" } else { "archive" }, cx.listener(
                                |this, _, _, cx| this.archive(cx),
                            )))
                        })
                        .child(self.more_menu(MoreMenu { unread, archived, muted, assist: !companion && !icons, suggest, archive: !icons }, cx)),
                ),
        )
    }

    /// A quiet strip of view keys under the list, so the keys are learnt by looking.
    fn render_list_footer(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        use crate::keymap::ShortcutAction as S;
        let keys = cx.try_global::<crate::keymap::KeyBindings>()?;
        let item = |a: S, label: &'static str| {
            keys.hint(a).map(|h| div().flex_none().flex().items_center().gap(px(5.)).child(kbd(t, h)).child(label))
        };
        Some(
            div()
                .h(px(32.))
                .flex_none()
                .px(px(16.))
                .flex()
                .items_center()
                .gap(px(12.))
                .overflow_hidden()
                .border_t_1()
                .border_color(t.divider)
                .text_size(px(11.5))
                .text_color(t.text4)
                .children(item(S::Inbox, "Inbox"))
                .children(item(S::Chats, "Chats"))
                .children(item(S::Mail, "Mail"))
                .child(div().flex_1())
                // The narrowest list has no room for a fourth key.
                .when(width >= 330., |d| d.children(item(S::ChatSwitcher, "jump"))),
        )
    }

    fn render_handle(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let dragging = self.drag_origin.is_some();
        div()
            .id("split-handle")
            .w(px(1.))
            .h_full()
            .flex_none()
            .bg(if dragging { t.text4 } else { t.divider })
            .child(
                div()
                    .id("split-hit")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-4.))
                    .w(px(9.))
                    .cursor_col_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            this.drag_origin = Some((crate::zoom::unscale(ev.position.x.to_f64() as f32), width));
                            cx.notify();
                        }),
                    ),
            )
    }

    fn render_list(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let m = self.model.read(cx);
        let searching = m.is_searching();
        let count = if searching { m.hits.len() } else { m.items.len() };
        let empty = m.is_loaded() && count == 0;
        let filtered = m.account_filter.is_some() || m.filter != FeedFilter::All;
        let whose = match m.space {
            None => "all your",
            Some(Space::Personal) => "your personal",
            Some(Space::Work) => "your work",
        };
        let (empty_icon, empty_text) = if searching {
            ("search-x", ("No matches".to_string(), format!("Nothing found for “{}”.", m.search.trim())))
        } else if m.filter == FeedFilter::Archived {
            ("archive", ("Nothing archived".into(), "Conversations you archive wait here.".into()))
        } else if filtered {
            ("inbox", ("Nothing here yet".into(), "New messages from this account land here.".into()))
        } else {
            match m.view {
                View::Inbox => (
                    "check",
                    (
                        "You are all caught up".into(),
                        format!("Unread chats and mail from {whose} accounts show here. Read conversations stay in Chats and Mail."),
                    ),
                ),
                View::Chats => ("message-circle", ("No chats yet".into(), format!("Chats from {whose} chat accounts show here."))),
                View::Mail => ("mail", ("No mail yet".into(), format!("Mail from {whose} mail accounts shows here."))),
            }
        };
        div()
            .id("list-pane")
            .key_context("ConversationList")
            .role(Role::Group)
            .aria_label("Conversations")
            .track_focus(&self.list_focus)
            .w(px(width))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_list_header(t, cx))
            .child(if empty {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .px(px(24.))
                    .pb(px(40.))
                    .child(svg().path(format!("icons/{empty_icon}.svg")).mb(px(4.)).size(px(22.)).text_color(t.text4))
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(empty_text.0))
                    .child(div().max_w(px(300.)).line_height(px(19.)).text_color(t.text3).text_center().child(empty_text.1))
                    .into_any_element()
            } else {
                self.conversations.clone().cached(StyleRefinement::default().flex_1().min_h_0().w_full()).into_any_element()
            })
            .children(self.render_list_footer(t, width, cx))
    }

    fn render_thread(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let content = (crate::media::generation(), crate::embeds::generation(), crate::zoom::generation(), crate::embeds::enabled());
        let before = self.content_gen.replace(content);
        if before.2 != content.2 || before.3 != content.3 {
            self.thread_list.remeasure();
        } else if before != content {
            for run in self.thread_cache.borrow().media_runs() {
                self.thread_list.remeasure_items(run);
            }
        }
        let m = self.model.read(cx);
        if m.thread.is_none() {
            let keys = cx.try_global::<crate::keymap::KeyBindings>();
            let jump = keys.and_then(|k| k.hint(crate::keymap::ShortcutAction::ChatSwitcher));
            let ask = keys.and_then(|k| k.hint(crate::keymap::ShortcutAction::NewAsk));
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .text_color(t.text3)
                .window_control_area(WindowControlArea::Drag)
                .when(m.is_loaded(), |d| {
                    d.child(div().font_weight(FontWeight::MEDIUM).text_color(t.text2).child("Select a conversation")).child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .when_some(jump, |d, k| d.child(kbd(t, k)).child("jump to a chat"))
                            .when_some(ask, |d, k| d.child(div().w(px(4.))).child(kbd(t, k)).child("ask Birdsong")),
                    )
                })
                .into_any_element();
        }
        let email = m.thread.as_ref().is_some_and(|(c, _)| c.kind == AccountKind::Email);
        let model = self.model.clone();
        let theme = *t;
        let thread_cache = self.thread_cache.clone();
        let last_out = m.thread.as_ref().map(|(c, msgs)| (c.id.clone(), msgs.len(), msgs.iter().rposition(|m| m.outbound)));
        let thread_item = move |ix: usize, _: &mut Window, cx: &mut App| -> AnyElement {
            let m = model.read(cx);
            let Some((c, msgs)) = m.thread.as_ref() else { return div().into_any_element() };
            let Some(msg) = msgs.get(ix) else {
                return match m.pending_for(&c.id).nth(ix - msgs.len()) {
                    Some(p) => pending_bubble(&theme, p, model.clone()).into_any_element(),
                    None => div().into_any_element(),
                };
            };
            let prev = ix.checked_sub(1).and_then(|p| msgs.get(p));
            let next = msgs.get(ix + 1);
            if c.kind == AccountKind::Email {
                let body = {
                    let mut cache = thread_cache.borrow_mut();
                    if !msg.attachments.is_empty() {
                        cache.note_media(ix);
                    }
                    cache.plain(msg)
                };
                email_card(&theme, msg, body, ix == 0, ix + 1 == msgs.len()).into_any_element()
            } else {
                let (prepared, new_day) = {
                    let mut cache = thread_cache.borrow_mut();
                    let here = cache.get(msg);
                    let new_day = here.day.is_none() || prev.is_none_or(|p| cache.get(p).day != here.day);
                    if !msg.attachments.is_empty() || here.link().is_some() {
                        cache.note_media(ix);
                    }
                    (here, new_day)
                };
                let last = match &last_out {
                    Some((id, len, last)) if *id == c.id && *len == msgs.len() => *last,
                    _ => msgs.iter().rposition(|m| m.outbound),
                };
                let receipt = (last == Some(ix)).then(|| receipt_label(msg.receipt)).flatten();
                let swipe = m.swipe.as_ref().filter(|s| s.id == msg.id).map_or(0., |s| s.dx);
                let replying = m.reply_to.as_ref().is_some_and(|r| r.id == msg.id);
                let can_react = m.engine.supports_reactions(&c.account_id);
                let look = BubbleLook { group: c.participants.len() > 2, new_day, swipe, receipt, replying, can_react };
                chat_bubble(&theme, msg, &prepared, prev, next, look, model.clone()).into_any_element()
            }
        };
        let thread = list(self.thread_list.clone(), move |ix, window, cx| {
            // Each item sits in the centered content column.
            div().w_full().flex().justify_center().child(div().w_full().max_w(px(CONTENT_MAX)).child(thread_item(ix, window, cx))).into_any_element()
        })
        .flex_1()
        .px(px(24.))
        .pb(px(12.));
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let paths = paths.paths().to_vec();
                this.model.update(cx, |m, cx| m.attach(paths, cx));
            }))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(gpui_kit::hsla(0., 0., 0.5, 0.06)))
            .when(!email, |d| d.child(crate::moonrise::ambient(*t, crate::appearance::Appearance::get(cx).backdrop)))
            .children(self.render_thread_header(t, width, cx))
            .child(crate::assistant::summary_card(&self.model, t, cx))
            .child(thread)
            .child(
                div()
                    .key_context("Composer")
                    .on_action(cx.listener(|this, _: &SendMessage, w, cx| this.send(w, cx)))
                    .flex_none()
                    .w_full()
                    .max_w(px(CONTENT_MAX + 48.))
                    .mx_auto()
                    .px(px(24.))
                    .pb(px(16.))
                    .pt(px(4.))
                    .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Paste, _, cx| {
                        if this.paste_files(cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &gpui_kit::component::input::MoveUp, _, cx| {
                        if this.move_mention(false, cx) || this.move_emoji(false, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &gpui_kit::component::input::MoveDown, _, cx| {
                        if this.move_mention(true, cx) || this.move_emoji(true, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &gpui_kit::component::input::IndentInline, window, cx| {
                        if this.mention.is_some() {
                            this.pick_mention(None, window, cx);
                            cx.stop_propagation();
                        } else if this.emoji.is_some() {
                            this.pick_emoji(None, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, _, cx| {
                        if this.mention.take().is_some() | this.emoji.take().is_some() {
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }))
                    .children(self.mention_list(t, cx))
                    .children(self.emoji_list(t, cx))
                    .child(crate::assistant::suggestion_bar(&self.model, &self.composer, t, cx))
                    .children(self.reply_banner(t, cx))
                    .children(self.attachment_tray(t, cx))
                    .child(self.composer_card(t, width, cx)),
            )
            .into_any_element()
    }

    /// The composer card: the text on top, and a toolbar row under it with attach (and,
    /// in chats, emoji and mention), the sending account, the key hints and a round send
    /// button on the right.
    /// `width` is the thread pane's: a narrow pane drops the hints, so Send always fits.
    fn composer_card(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let m = self.model.read(cx);
        let conv = m.selected_conversation();
        let email = conv.is_some_and(|c| c.kind == AccountKind::Email);
        let via = conv.filter(|c| !m.source_info(c).name.is_empty()).map(|c| {
            let info = m.source_info(c);
            (info.name.clone(), hex(&info.color))
        });
        let chat = !email && conv.is_some_and(|c| !crate::companion::is_companion(&c.account_id));
        let hint = match (email, chat) {
            (true, _) if width < 520. => None,
            (_, true) if width < 460. => (width >= 340.).then_some("↵ to send"),
            (_, true) => Some("@ to mention · : for emoji · ↵ to send"),
            _ => Some("↵ to send"),
        };
        let has_text = !self.composer.read(cx).value().trim().is_empty() || !m.attachments.is_empty();
        // Email offers Reply (sender only) and Reply All (everyone on the newest mail).
        let reply_modes = (email && m.can_reply_all()).then_some(m.reply_all);
        let mode_chip = |id: &'static str, label: &'static str, tip: &'static str, active: bool, all: bool| {
            div()
                .id(id)
                .flex_none()
                .h(px(22.))
                .px(px(8.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .text_size(px(12.))
                .when(active, |d| d.bg(t.hover).text_color(t.text))
                .when(!active, |d| d.text_color(t.text3))
                .hover(|s| s.bg(t.hover))
                .cursor_pointer()
                .child(label)
                .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(w, cx))
                .on_click(cx.listener(move |this, _, _, cx| this.model.update(cx, |m, cx| m.set_reply_all(all, cx))))
        };
        let footer_icon = |id: &'static str, icon: &'static str, tip: &'static str| {
            crate::components::with_a11y(div().id(id), t, tip)
                .flex_none()
                .size(px(28.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(t.hover))
                .cursor_pointer()
                .child(svg().path(format!("icons/{icon}.svg")).size(px(15.)).text_color(t.text3))
                .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(w, cx))
        };
        div()
            .rounded(px(12.))
            .border_1()
            .border_color(t.border)
            .bg(t.raised)
            .pl(px(14.))
            .pr(px(8.))
            .pt(px(10.))
            .pb(px(8.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().min_w_0().child(Textarea::new(&self.composer).appearance(false).aria_label("Message")))
            .child(
                div()
                    .h(px(28.))
                    .ml(px(-6.))
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(footer_icon("attach", "paperclip", "Attach a photo or file").on_click(cx.listener(|this, _, _, cx| this.pick_files(cx))))
                    .when(chat, |d| {
                        d.child(footer_icon("emoji", "face-slightly-smiling", "Emoji").on_click(cx.listener(|this, _, w, cx| this.insert_trigger(":", w, cx))))
                            .child(footer_icon("mention", "at-sign", "Mention someone").on_click(cx.listener(|this, _, w, cx| this.insert_trigger("@", w, cx))))
                    })
                    .children(via.filter(|_| email).map(|(name, color)| {
                        div()
                            .min_w_0()
                            .ml(px(4.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .text_color(t.text3)
                            .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                            .child(div().min_w_0().truncate().child(name))
                    }))
                    .children(reply_modes.map(|all| {
                        div()
                            .flex_none()
                            .ml(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(mode_chip("reply-one", "Reply", "Reply to the sender only", !all, false))
                            .child(mode_chip("reply-all", "Reply All", "Reply to the sender and everyone on the mail", all, true))
                    }))
                    .child(div().flex_1())
                    .children(hint.map(|h| div().flex_none().mr(px(8.)).text_size(px(11.5)).text_color(t.text4).child(h)))
                    .child(
                        crate::components::with_a11y(div().id("send"), t, "Send")
                            .flex_none()
                            .size(px(28.))
                            .rounded_full()
                            .bg(t.primary)
                            .when(!has_text, |d| d.opacity(0.45))
                            .hover(|s| s.opacity(0.85))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .child(svg().path("icons/arrow-up.svg").size(px(14.)).text_color(t.primary_fg))
                            .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new("Send").build(w, cx))
                            .on_click(cx.listener(|this, _, w, cx| this.send(w, cx))),
                    ),
            )
    }

    /// Types `@` or `:` at the caret, with a space before it when needed, so the mention
    /// or emoji picker opens.
    fn insert_trigger(&mut self, trigger: &str, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.composer.read(cx);
        let value = state.value();
        let before = value.get(..state.cursor()).unwrap_or("");
        let text = if before.is_empty() || before.ends_with(char::is_whitespace) { trigger.to_string() } else { format!(" {trigger}") };
        self.composer.update(cx, |s, cx| {
            s.replace(text, window, cx);
            s.focus(window, cx);
        });
        self.update_mention(cx);
        self.update_emoji(cx);
    }

    fn pick_files(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some("Attach".into()) });
        let model = self.model.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                model.update(cx, |m, cx| m.attach(paths, cx));
            }
        })
        .detach();
    }

    fn paste_files(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else { return false };
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::ExternalPaths(p) => paths.extend(p.paths().iter().cloned()),
                ClipboardEntry::Image(img) => {
                    let ext = img.format.mime_type().rsplit('/').next().unwrap_or("png").replace("svg+xml", "svg");
                    let dir = std::env::temp_dir().join("birdsong-paste");
                    let stamp = chrono::Local::now().format("%Y-%m-%d at %H.%M.%S").to_string();
                    if std::fs::create_dir_all(&dir).is_err() {
                        continue;
                    }
                    let path = paste_path(&dir, &stamp, &ext, |p| p.exists());
                    if std::fs::write(&path, &img.bytes).is_ok() {
                        paths.push(path);
                    }
                }
                _ => {}
            }
        }
        if paths.is_empty() {
            return false;
        }
        self.model.update(cx, |m, cx| m.attach(paths, cx));
        true
    }

    fn attachment_tray(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let files = self.model.read(cx).attachments.clone();
        if files.is_empty() {
            return None;
        }
        let model = self.model.clone();
        Some(div().mb(px(6.)).flex().flex_wrap().gap(px(8.)).children(files.into_iter().enumerate().map(move |(i, path)| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let image = is_image_path(&path);
            let model = model.clone();
            div()
                .relative()
                .child(if image {
                    img(path.clone()).size(px(64.)).rounded(px(10.)).object_fit(ObjectFit::Cover).into_any_element()
                } else {
                    div()
                        .h(px(64.))
                        .max_w(px(200.))
                        .px(px(12.))
                        .rounded(px(10.))
                        .bg(t.raised)
                        .flex()
                        .items_center()
                        .text_size(px(12.5))
                        .text_color(t.text2)
                        .child(div().truncate().child(name))
                        .into_any_element()
                })
                .child(
                    crate::components::with_a11y(div().id(SharedString::from(format!("detach-{i}"))), t, "Remove attachment")
                        .absolute()
                        .top(px(-6.))
                        .right(px(-6.))
                        .size(px(20.))
                        .rounded(px(10.))
                        .bg(t.raised)
                        .border_1()
                        .border_color(t.border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.))
                        .text_color(t.text2)
                        .cursor_pointer()
                        .child("✕")
                        .on_click(move |_, _, cx| model.update(cx, |m, cx| m.detach(i, cx))),
                )
        })))
    }

    fn reply_banner(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let m = self.model.read(cx);
        let r = m.reply_to.as_ref()?;
        let who = if r.outbound { "yourself".to_string() } else { crate::format::sender_name(&r.sender_name) };
        let (_, rest) = text::split_reply(&r.body);
        let snippet = text::plain(rest).replace('\n', " ");
        let snippet = if snippet.is_empty() && !r.attachments.is_empty() { "Attachment".to_string() } else { snippet };
        let note = (!m.reply_threads()).then_some("This network can't thread replies, so it sends as a normal message");
        let model = self.model.clone();
        Some(
            div()
                .mb(px(6.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(10.))
                .bg(t.raised)
                .border_l_2()
                .border_color(t.accent)
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text2)
                                .child(format!("Replying to {who}")),
                        )
                        .child(div().truncate().text_size(px(12.5)).text_color(t.text3).child(snippet))
                        .children(note.map(|n| div().text_size(px(11.)).text_color(t.text3).child(n))),
                )
                .child(
                    crate::components::with_a11y(div().id("cancel-reply"), t, "Cancel reply")
                        .flex_none()
                        .px(px(6.))
                        .rounded(px(6.))
                        .text_color(t.text3)
                        .hover(|s| s.bg(t.hover))
                        .cursor_pointer()
                        .child("✕")
                        .on_click(move |_, _, cx| {
                            model.update(cx, |m, cx| {
                                m.cancel_reply(cx);
                            });
                        }),
                ),
        )
    }

    fn begin_edit(&mut self, id: String, body: String, window: &mut Window, cx: &mut Context<Self>) {
        // Keep the text of a draft that is already open.
        self.save_edit(cx);
        if self.outbox_edit.is_some() {
            return;
        }
        let editing = id.clone();
        self.model.update(cx, |m, _| m.set_outbox_editing(Some(editing)));
        let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10));
        state.update(cx, |s, cx| {
            s.set_value(body, window, cx);
            s.focus(window, cx);
        });
        self.outbox_edit = Some((id, state));
        cx.notify();
    }

    #[cfg(feature = "snapshot")]
    pub fn type_for_snapshot(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.insert(text.to_string(), window, cx);
            s.focus(window, cx);
        });
        self.update_mention(cx);
        self.update_emoji(cx);
    }

    #[cfg(feature = "snapshot")]
    pub fn composer_text(&self, cx: &App) -> String {
        self.composer.read(cx).value().to_string()
    }

    #[cfg(feature = "snapshot")]
    pub fn edit_first_draft_for_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.model.read(cx).pending_outbox().next().map(|i| (i.id.clone(), i.body.clone()));
        if let Some((id, body)) = first {
            self.begin_edit(id, body, window, cx);
        }
    }

    fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some((id, state)) = self.outbox_edit.take() else { return };
        let body = state.read(cx).value().trim().to_string();
        if body.is_empty() {
            // An empty draft cannot be sent: keep the editor open.
            self.outbox_edit = Some((id, state));
            self.model.update(cx, |_, cx| cx.emit(crate::model::ModelEvent::Toast("The draft is empty. Type a message or discard it.".into())));
            return;
        }
        let unchanged = self.model.read(cx).pending_outbox().any(|i| i.id == id && i.body == body);
        self.model.update(cx, |m, cx| {
            m.set_outbox_editing(None);
            if !unchanged {
                m.edit_draft(&id, &body, cx);
            }
        });
        self.send_blocked_until = Some(std::time::Instant::now() + Duration::from_millis(600));
        cx.notify();
    }

    /// Sends that failed. Their text stays here until the person retries or discards
    /// them; nothing is sent again on its own.
    fn failed_drafts(&self, t: &Theme, failed: Vec<birdsong_core::OutboxItem>, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let cards = failed.into_iter().map(|item| {
            let (retry_id, discard_id) = (item.id.clone(), item.id.clone());
            let to = crate::drafts_ui::recipient(&item);
            let network = item.network.clone().unwrap_or_else(|| if item.envelope.is_some() { "Email".into() } else { "Message".into() });
            let meta = format!("{network} · {}", crate::drafts_ui::age(item.created_at, now));
            let error = item.error.clone().unwrap_or_else(|| "The send failed.".into());
            div()
                .p(px(16.))
                .rounded(px(14.))
                .bg(t.raised)
                .border_1()
                .border_color(t.destructive.opacity(0.4))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().truncate().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(to))
                        .child(div().truncate().text_size(px(12.)).text_color(t.text3).child(meta)),
                )
                .child(
                    div()
                        .rounded(px(12.))
                        .bg(t.field)
                        .px(px(14.))
                        .py(px(10.))
                        .text_size(px(13.5))
                        .line_height(relative(1.5))
                        .text_color(t.text)
                        .child(item.body.clone()),
                )
                .child(div().text_size(px(12.5)).line_height(relative(1.45)).text_color(t.destructive).child(error))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(relative(1.45))
                        .text_color(t.text3)
                        .child("Check the chat before you retry: the message may have gone out. Retry puts the draft back above; it sends only when you press Send."),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .id(SharedString::from(format!("fdis-{}", item.id)))
                                .px(px(10.))
                                .h(px(30.))
                                .flex()
                                .items_center()
                                .rounded(px(8.))
                                .text_size(px(12.5))
                                .text_color(t.text3)
                                .hover(|s| s.bg(t.destructive.opacity(0.1)).text_color(t.destructive))
                                .cursor_pointer()
                                .child("Discard")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let id = discard_id.clone();
                                    this.model.update(cx, |m, cx| m.discard_failed(&id, cx))
                                })),
                        )
                        .child(div().flex_1())
                        .child(pill_button(t, SharedString::from(format!("fretry-{}", item.id)), "Retry", false, cx.listener(move |this, _, _, cx| {
                            let id = retry_id.clone();
                            this.model.update(cx, |m, cx| m.retry_failed(&id, cx))
                        }))),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().pt(px(4.)).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text3).child("Not sent"))
            .children(cards)
            .into_any_element()
    }

    fn render_outbox(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let (vw, vh) = (crate::zoom::unscale(viewport.width.to_f64() as f32), crate::zoom::unscale(viewport.height.to_f64() as f32));
        let top = (vh * 0.07).clamp(16., 64.);
        let editing = self.outbox_edit.clone();
        let now = birdsong_core::now_millis();
        let failed: Vec<_> = self.model.read(cx).failed_outbox().cloned().collect();
        let failed_section = (!failed.is_empty()).then(|| self.failed_drafts(t, failed, now, cx));
        let m = self.model.read(cx);
        let items: Vec<_> = m.pending_outbox().cloned().collect();
        let count = items.len();
        let close = cx.listener(|this, _, _, cx| {
            this.model.update(cx, |m, cx| {
                m.outbox_open = false;
                cx.notify();
            })
        });
        let header = div()
            .flex_none()
            .px(px(22.))
            .pt(px(18.))
            .pb(px(14.))
            .flex()
            .items_start()
            .gap(px(12.))
            .border_b_1()
            .border_color(t.divider)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Drafts to approve"))
                            .when(count > 0, |d| {
                                d.child(
                                    div()
                                        .px(px(7.))
                                        .h(px(20.))
                                        .flex()
                                        .items_center()
                                        .rounded_full()
                                        .bg(t.primary)
                                        .text_color(t.primary_fg)
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(count.to_string()),
                                )
                            }),
                    )
                    .child(div().text_size(px(12.5)).text_color(t.text3).child("Nothing is sent until you approve it.")),
            )
            .child(
                crate::components::with_a11y(div().id("outbox-close"), t, "Close drafts to approve")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .text_color(t.text3)
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .cursor_pointer()
                    .child("✕")
                    .on_click(close),
            );
        let empty = div()
            .py(px(56.))
            .px(px(30.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .size(px(44.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(t.live.opacity(0.14))
                    .text_color(t.live)
                    .text_size(px(20.))
                    .child("✓"),
            )
            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("You're all caught up"))
            .child(
                div()
                    .max_w(px(340.))
                    .text_center()
                    .text_size(px(12.5))
                    .line_height(relative(1.5))
                    .text_color(t.text3)
                    .child("Replies drafted by auto-draft, the assistant or Claude Code wait here until you send or discard them."),
            );
        let cards = items.into_iter().map(|item| {
            let (approve_id, reject_id) = (item.id.clone(), item.id.clone());
            let (edit_id, edit_body) = (item.id.clone(), item.body.clone());
            let editor = editing.as_ref().filter(|(id, _)| *id == item.id).map(|(_, s)| s.clone());
            let is_editing = editor.is_some();
            let is_sending = m.sending.contains(&item.id);
            let to = crate::drafts_ui::recipient(&item);
            let network = item.network.clone().unwrap_or_else(|| if item.envelope.is_some() { "Email".into() } else { "Message".into() });
            let meta = format!("{network} · {} · {}", crate::drafts_ui::origin(&item.created_by), crate::drafts_ui::age(item.created_at, now));
            let warning = crate::assistant::draft_warning(&item);
            let is_mail = item.envelope.is_some();
            // Which account sends it matters when there are two mail accounts.
            let from = m.statuses.iter().find(|s| s.account.id == item.account_id).map(|s| {
                if s.account.self_handle.is_empty() || s.account.self_handle == s.account.label { s.account.label.clone() } else { format!("{} · {}", s.account.label, s.account.self_handle) }
            });
            let mail_rows = item.envelope.clone().map(|e| {
                let line = |label: &'static str, value: String, strong: bool| {
                    div()
                        .flex()
                        .gap(px(10.))
                        .text_size(px(12.5))
                        .child(div().w(px(54.)).flex_none().text_color(t.text3).child(label))
                        .child(div().flex_1().min_w_0().text_color(t.text).when(strong, |d| d.font_weight(FontWeight::SEMIBOLD)).child(value))
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(line("To", e.to.join(", "), false))
                    .when(!e.cc.is_empty(), |d| d.child(line("Cc", e.cc.join(", "), false)))
                    .child(line("Subject", e.subject.clone(), true))
                    .children(from.clone().map(|f| line("From", f, false)))
            });
            let body = match editor {
                Some(state) => div()
                    .rounded(px(12.))
                    .bg(t.field)
                    .border_1()
                    .border_color(t.accent.opacity(0.6))
                    .px(px(12.))
                    .py(px(10.))
                    .child(Textarea::new(&state).appearance(false).aria_label("Edit draft"))
                    .into_any_element(),
                None if is_mail => div()
                    .rounded(px(12.))
                    .bg(t.field)
                    .px(px(14.))
                    .py(px(12.))
                    .text_size(px(13.5))
                    .line_height(relative(1.5))
                    .text_color(t.text)
                    .child(item.body.clone())
                    .into_any_element(),
                None => div()
                    .flex()
                    .justify_end()
                    .child(
                        div()
                            .max_w(relative(0.86))
                            .px(px(14.))
                            .py(px(9.))
                            .rounded(px(18.))
                            .rounded_br(px(6.))
                            .bg(t.bubble_out)
                            .text_color(t.bubble_out_text)
                            .text_size(px(14.))
                            .line_height(relative(1.45))
                            .child(item.body.clone()),
                    )
                    .into_any_element(),
            };
            let send_label: &'static str = if is_mail { "Send email" } else { "Send" };
            div()
                .p(px(16.))
                .rounded(px(14.))
                .bg(t.raised)
                .border_1()
                .border_color(t.divider)
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .size(px(32.))
                                .flex_none()
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(t.muted)
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text2)
                                .child(crate::drafts_ui::initials(&to)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().truncate().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(to.clone()))
                                .child(div().truncate().text_size(px(12.)).text_color(t.text3).child(meta)),
                        ),
                )
                .children(mail_rows)
                .child(body)
                .children(warning.map(|w| {
                    div()
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(8.))
                        .bg(t.amber.opacity(0.12))
                        .text_size(px(12.))
                        .text_color(t.amber)
                        .child(w)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .when(is_editing, |d| {
                            d.child(div().flex_1())
                                .child(pill_button(t, SharedString::from(format!("cancel-{}", item.id)), "Cancel", false, cx.listener(|this, _, _, cx| {
                                    this.outbox_edit = None;
                                    this.model.update(cx, |m, _| m.set_outbox_editing(None));
                                    cx.notify();
                                })))
                                .child(pill_button(t, SharedString::from(format!("save-{}", item.id)), "Save", true, cx.listener(|this, _, _, cx| this.save_edit(cx))))
                        })
                        .when(!is_editing && is_sending, |d| {
                            d.child(div().flex_1()).child(div().h(px(30.)).flex().items_center().px(px(6.)).text_size(px(12.5)).text_color(t.text3).child("Sending…"))
                        })
                        .when(!is_editing && !is_sending, |d| {
                            d.child(
                                div()
                                    .id(SharedString::from(format!("rej-{}", item.id)))
                                    .px(px(10.))
                                    .h(px(30.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(8.))
                                    .text_size(px(12.5))
                                    .text_color(t.text3)
                                    .hover(|s| s.bg(t.destructive.opacity(0.1)).text_color(t.destructive))
                                    .cursor_pointer()
                                    .child("Discard")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = reject_id.clone();
                                        this.model.update(cx, |m, cx| m.reject(&id, cx))
                                    })),
                            )
                            .child(div().flex_1())
                            .child(pill_button(t, SharedString::from(format!("edit-{}", item.id)), "Edit", false, cx.listener(move |this, _, w, cx| {
                                this.begin_edit(edit_id.clone(), edit_body.clone(), w, cx)
                            })))
                            .child(pill_button(t, SharedString::from(format!("ok-{}", item.id)), send_label, true, cx.listener(move |this, _, _, cx| {
                                if this.send_blocked_until.is_some_and(|until| std::time::Instant::now() < until) {
                                    return;
                                }
                                let id = approve_id.clone();
                                this.model.update(cx, |m, cx| m.approve(id, cx))
                            })))
                        }),
                )
        });
        div()
            .id("outbox-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .bg(t.scrim)
            .flex()
            .justify_center()
            .items_start()
            .pt(px(top))
            .on_click(cx.listener(|this, _, _, cx| {
                this.model.update(cx, |m, cx| {
                    m.outbox_open = false;
                    cx.notify();
                })
            }))
            .child(
                div()
                    .id("outbox")
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .w(px(600f32.min(vw - 32.).max(0.)))
                    .max_h(px(680f32.min(vh - top - 16.).max(0.)))
                    .rounded(px(16.))
                    .bg(t.page)
                    .border_1()
                    .border_color(t.border)
                    .shadow_2xl()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(
                        div()
                            .id("outbox-list")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p(px(14.))
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .when(count == 0 && failed_section.is_none(), |d| d.child(empty))
                            .children(cards)
                            .children(failed_section),
                    ),
            )
    }
}

const TOOL_SLOT: f32 = 38.;
const TITLE_MIN: f32 = 80.;

struct MoreMenu {
    unread: bool,
    archived: bool,
    muted: bool,
    assist: bool,
    suggest: bool,
    archive: bool,
}

fn tool_button(
    t: &Theme,
    id: &'static str,
    label: impl Into<SharedString>,
    icon: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label = label.into();
    let el = div()
        .id(id)
        .flex_none()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .hover(|s| s.bg(t.hover))
        .cursor_pointer()
        .child(svg().path(format!("icons/{icon}.svg")).size(px(15.)).text_color(t.text3));
    let spoken = label.clone();
    crate::components::with_a11y(el, t, spoken)
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx))
        .on_click(on_click)
}

/// A tooltip label with the action's key after it, when it has one.
fn with_key(label: &'static str, key: Option<String>) -> SharedString {
    match key {
        Some(k) => format!("{label}  {k}").into(),
        None => label.into(),
    }
}

/// A 28 pt icon button for the sidebar and pane headers.
fn icon_button(
    t: &Theme,
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    tip: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let tip = tip.into();
    let el = div()
        .id(id)
        .flex_none()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .hover(|s| s.bg(t.nav_hover))
        .cursor_pointer()
        .child(svg().path(format!("icons/{icon}.svg")).size(px(15.)).text_color(t.text3));
    crate::components::with_a11y(el, t, label)
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
        .on_click(on_click)
}

/// A key hint chip, set in monospace, as T3 Code shows next to its controls.
pub(crate) fn kbd(t: &Theme, keys: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px(px(4.))
        .h(px(16.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .border_1()
        .border_color(t.border)
        .font_family(MONO)
        .text_size(px(10.5))
        .font_weight(FontWeight::NORMAL)
        .text_color(t.text3)
        .child(keys.into())
}

/// The monospace face for key hints.
pub(crate) const MONO: &str = "Menlo";

fn pill_button(
    t: &Theme,
    id: SharedString,
    label: &'static str,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let el = div()
        .id(id)
        .px(px(10.))
        .h(px(28.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .when(primary, |d| d.bg(t.primary).text_color(t.primary_fg).hover(|s| s.opacity(0.9)))
        .when(!primary, |d| d.border_1().border_color(t.border).text_color(t.text2).hover(|s| s.bg(t.hover)))
        .cursor_pointer()
        .child(label);
    crate::components::with_a11y(el, t, label).on_click(on_click)
}

/// How long the caret keeps blinking after the last keystroke, click or focus. Each
/// blink redraws the whole window, so a caret left blinking in an idle window costs
/// two full redraws a second, most of the app's idle CPU. After this it stays
/// visible and steady, as GNOME does by default.
const CARET_BLINK_FOR: Duration = Duration::from_secs(10);

/// Sets the caret blink for the window's state. gpui-component restarts the blink
/// when a window becomes active but never stops it when the window goes inactive: the
/// caret is hidden then, yet its 500 ms timer keeps notifying the focused input, and
/// each tick redraws the whole window, twice a second for as long as Birdsong sits in
/// the background with the composer or search field focused. A steady caret has no
/// timer, so hold it steady while inactive; while active, blink for a while after
/// each activity.
fn caret_policy(window: &Window, cx: &mut App) {
    use gpui_kit::component::input::CursorBlink;
    use gpui_kit::component::theme::Theme as Kit;
    let blink = if window.is_window_active() {
        CursorBlink::default().with_idle_timeout(CARET_BLINK_FOR)
    } else {
        CursorBlink::steady()
    };
    if Kit::global(cx).cursor_blink != blink {
        Kit::global_mut(cx).cursor_blink = blink;
        // The inputs read the policy from the Base theme, and re-time their blink
        // when it changes.
        Kit::sync_base(cx);
    }
}

/// The conversation (or search result) rows, as their own view so GPUI can cache them.
/// Drawn as part of the workspace they were re-laid-out and repainted on every frame,
/// which while scrolling a thread or typing was about 40% of each frame. Cached, they
/// redraw only when something they read changes: the model (feed, selection, search),
/// their own hover and scroll, or a window refresh (theme, loaded avatars). Their time
/// labels are clock times and days, so the next feed change after midnight updates them.
pub struct ConversationList {
    model: Entity<Model>,
    scroll: UniformListScrollHandle,
}

impl Render for ConversationList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "bench")]
        crate::bench::LIST_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let theme = Theme::get(cx);
        let m = self.model.read(cx);
        // One more row at the end when the list may have more: it loads the next page
        // as soon as it scrolls into view, and can be clicked too.
        let more = !m.is_searching() && m.feed_has_more();
        let count = if m.is_searching() { m.hits.len() } else { m.items.len() + usize::from(more) };
        let model = self.model.clone();
        uniform_list("conversations", count, move |range, _, cx| {
            let end = model.read(cx).items.len();
            if more && range.contains(&end) {
                let model = model.clone();
                cx.defer(move |cx| model.update(cx, |m, cx| m.show_more(cx)));
            }
            let m = model.read(cx);
            range
                .filter_map(|ix| {
                    if more && ix == end {
                        Some(show_more_row(&theme, model.clone()).into_any_element())
                    } else if m.is_searching() {
                        m.hits.get(ix).map(|h| {
                            let sel = m.selected.as_deref() == Some(h.message.conversation_id.as_str());
                            search_row(&theme, h, sel, model.clone()).into_any_element()
                        })
                    } else {
                        m.items.get(ix).map(|item| {
                            let sel = m.selected.as_deref() == Some(item.conversation.id.as_str());
                            conversation_row(&theme, item, sel, model.clone()).into_any_element()
                        })
                    }
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .pt(px(6.))
        .size_full()
    }
}

fn conversation_row(t: &Theme, item: &FeedItem, selected: bool, model: Entity<Model>) -> impl IntoElement {
    let c = &item.conversation;
    let info = SourceInfo::of_item(item);
    let unread = c.unread_count > 0;
    let body = text::plain(&item.preview);
    let preview = format::preview_line(&item.preview_sender, item.last_outbound, &info.title, &body);
    let id = c.id.clone();
    let spoken = crate::components::row_label(&info.title, usize::try_from(c.unread_count).unwrap_or(0));
    list_slot(
        div()
            .id(SharedString::from(c.id.clone()))
            .role(Role::ListItem)
            .aria_label(spoken)
            .aria_selected(selected)
            .size_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(10.))
            .rounded(px(8.))
            .when(selected, |d| d.bg(t.selected))
            .when(!selected, |d| d.hover(|s| s.bg(t.hover)))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                let id = id.clone();
                model.update(cx, |m, cx| m.select(&id, cx));
            })
            .child(crate::avatar::chat_avatar(t, &info.title, &c.external_id, &item.faces, 30., Some(&info)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(6.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(if unread { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                    .text_color(if unread || selected { t.text } else { t.text2 })
                                    .child(info.title.clone()),
                            )
                            .when(info.name != info.title, |d| d.child(div().flex_none().max_w(px(110.)).truncate().text_size(px(11.)).text_color(t.text4).child(info.name.clone())))
                            .child(div().flex_1())
                            .child(div().flex_none().text_size(px(11.5)).text_color(t.text4).child(format::inbox_label(c.last_activity))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_1().min_w_0().truncate().text_color(if unread { t.text2 } else { t.text3 }).child(preview))
                            .when(unread, |d| d.child(div().flex_none().size(px(7.)).rounded_full().bg(t.accent))),
                    ),
            ),
    )
}

/// A list row's slot: its fixed height, with the list's side padding and the 1 pt gap
/// under the row, so the rows can stay one uniform height.
fn show_more_row(t: &Theme, model: Entity<Model>) -> impl IntoElement {
    let el = div()
        .id("feed-show-more")
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .text_size(px(12.5))
        .text_color(t.text3)
        .hover(|s| s.bg(t.hover).text_color(t.text))
        .cursor_pointer()
        .child("Show more");
    list_slot(
        crate::components::with_a11y(el, t, "Show more conversations")
            .on_click(move |_, _, cx| model.update(cx, |m, cx| m.show_more(cx))),
    )
}

fn list_slot(row: impl IntoElement) -> Div {
    div().h(px(ROW_HEIGHT)).w_full().px(px(6.)).pb(px(1.)).child(row)
}

fn search_row(t: &Theme, h: &birdsong_core::SearchHit, selected: bool, model: Entity<Model>) -> impl IntoElement {
    let id = h.message.conversation_id.clone();
    let title = h.conversation_title.rsplit(" · ").next().unwrap_or(&h.conversation_title).to_string();
    let title_of_hit = title.clone();
    list_slot(
        div()
            .id(SharedString::from(format!("hit-{}", h.message.id)))
            .size_full()
            .px(px(10.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(1.))
            .rounded(px(8.))
            .when(selected, |d| d.bg(t.selected))
            .when(!selected, |d| d.hover(|s| s.bg(t.hover)))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                let id = id.clone();
                model.update(cx, |m, cx| m.select(&id, cx));
            })
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(div().flex_1().truncate().font_weight(FontWeight::MEDIUM).child(title))
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text4).child(format::inbox_label(h.message.sent_at))),
            )
            .child(
                div()
                    .truncate()
                    .text_color(t.text3)
                    .child(format::preview_line(&h.message.sender_name, h.message.outbound, &title_of_hit, &crate::bubble::snippet(&h.message.body, 300))),
            ),
    )
}

fn receipt_label(r: birdsong_core::Receipt) -> Option<String> {
    match r {
        birdsong_core::Receipt::None => None,
        birdsong_core::Receipt::Delivered(_) => Some("Delivered".into()),
        birdsong_core::Receipt::Read(at) => Some(format!("Read {}", format::time(at))),
    }
}

const REACTIONS: [(&str, &str); 7] =
    [("❤️", "Love"), ("👍", "Like"), ("😂", "Haha"), ("😮", "Wow"), ("😢", "Sad"), ("🙏", "Thanks"), ("🔥", "Fire")];

struct BubbleLook {
    group: bool,
    new_day: bool,
    swipe: f32,
    receipt: Option<String>,
    replying: bool,
    can_react: bool,
}

fn is_image_path(path: &std::path::Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "tiff" | "bmp")
    )
}

/// A message the user has sent that the service hasn't echoed back yet: greyed
/// while it is on its way, and kept (with a way to retry) if it failed.
fn pending_bubble(t: &Theme, p: &PendingSend, model: Entity<Model>) -> impl IntoElement {
    let failed = matches!(p.state, PendingState::Failed(_));
    // In transit the bubble is grey; once sent it takes your bubble color.
    let grey = p.state != PendingState::Sent;
    let dim = if failed { 0.6 } else { 1. };
    let id = p.id;
    let (retry, menu_model) = (model.clone(), model);
    let files = p.files.iter().map(|path| {
        if is_image_path(path) {
            img(path.clone()).max_w(px(260.)).max_h(px(260.)).rounded(px(10.)).object_fit(ObjectFit::Contain).into_any_element()
        } else {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            div()
                .px(px(12.))
                .py(px(9.))
                .rounded(px(10.))
                .bg(t.raised)
                .text_size(px(12.5))
                .text_color(t.text2)
                .child(div().truncate().child(name))
                .into_any_element()
        }
    });
    let bubble = (!p.body.is_empty()).then(|| {
        crate::components::chat::bubble(t, true, true)
            .when(grey, |d| d.bg(t.muted).text_color(t.text3))
            .child(p.body.clone())
    });
    div()
        .w_full()
        .flex()
        .flex_col()
        .pt(px(2.))
        .child({
            let row = div().id(SharedString::from(format!("pending-{id}"))).w_full().flex().justify_end().child(
                div()
                    .max_w(relative(0.72))
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(4.))
                    .opacity(dim)
                    .children(files)
                    .children(bubble),
            );
            if failed {
                row.cursor_pointer()
                    .on_click(move |_, _, cx| retry.update(cx, |m, cx| m.retry_pending(id, cx)))
                    .context_menu(move |menu, _, _| {
                        let (again, drop) = (menu_model.clone(), menu_model.clone());
                        menu.item(PopupMenuItem::new("Try Again").on_click(move |_, _, cx| {
                            again.update(cx, |m, cx| m.retry_pending(id, cx));
                        }))
                        .item(PopupMenuItem::new("Delete").on_click(move |_, _, cx| {
                            drop.update(cx, |m, cx| m.discard_pending(id, cx));
                        }))
                    })
                    .into_any_element()
            } else {
                row.into_any_element()
            }
        })
        .child(
            div()
                .w_full()
                .flex()
                .justify_end()
                .px(px(12.))
                .pt(px(3.))
                .text_size(px(11.))
                .text_color(if failed { t.destructive } else { t.text4 })
                .child(match p.state {
                    PendingState::Sending => "Sending…",
                    PendingState::Sent => "Sent",
                    PendingState::Failed(_) => "Not sent · click to try again",
                }),
        )
}

#[allow(clippy::too_many_arguments)]
fn chat_bubble(
    t: &Theme,
    msg: &Message,
    prepared: &crate::bubble::Prepared,
    prev: Option<&Message>,
    next: Option<&Message>,
    look: BubbleLook,
    model: Entity<Model>,
) -> impl IntoElement {
    let BubbleLook { group, new_day, swipe, receipt, replying, can_react } = look;
    let out = msg.outbound;
    let first_of_run = new_day || prev.is_none_or(|p| p.sender_handle != msg.sender_handle || msg.sent_at - p.sent_at > 300_000);
    let last_of_run = receipt.is_some() || next.is_none_or(|n| n.sender_handle != msg.sender_handle || n.sent_at - msg.sent_at > 300_000);
    let (quote, rest) = (prepared.quote.clone(), prepared.rest.clone());
    let reactions = msg.reactions.join(" ");
    let show_body = crate::media::shows_body(&rest, &msg.attachments);
    let media = crate::media::attachments(t, &msg.id, &msg.attachments, false);
    let embed = prepared.link().and_then(|u| crate::embeds::card(t, &msg.id, u, out));
    let time = prepared.time.clone();
    let face = (group && !out).then(|| {
        if last_of_run {
            avatar(t, &msg.sender_name, &msg.sender_handle, 24., None).into_any_element()
        } else {
            div().w(px(24.)).flex_none().into_any_element()
        }
    });
    let inset = if face.is_some() { 32. } else { 0. };
    let copy = rest.clone();
    let bubble = (show_body || quote.is_some()).then(|| {
        crate::components::chat::bubble(t, out, last_of_run)
            .when(replying, |d| d.border_2().border_color(t.accent))
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(quote.map(|q| {
                div()
                    .pl(px(8.))
                    .border_l_2()
                    .border_color(if out { t.bubble_out_text.opacity(0.4) } else { t.text4 })
                    .text_size(px(12.))
                    .opacity(0.75)
                    .line_clamp(2)
                    .child(q)
            }))
            .when(show_body, |d| d.child(rest))
    });
    div()
        .w_full()
        .flex()
        .flex_col()
        .pt(px(if first_of_run { 14. } else { 2. }))
        .when(new_day, |d| {
            d.child(
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .pt(px(12.))
                    .pb(px(4.))
                    .text_size(px(11.5))
                    .text_color(t.text4)
                    .child(format::day_heading(msg.sent_at)),
            )
        })
        .when(group && first_of_run && !out, |d| {
            d.child(
                div()
                    .pl(px(12. + inset))
                    .pb(px(3.))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(sender_tint(&msg.sender_handle, t.dark).1)
                    .child(crate::format::sender_name(&msg.sender_name)),
            )
        })
        .child({
            let id = msg.id.clone();
            let (m1, m2, m3, m4, m5) = (model.clone(), model.clone(), model.clone(), model.clone(), model.clone());
            let (id1, id2, id3, id4) = (id.clone(), id.clone(), id.clone(), id.clone());
            let shift = swipe.abs().min(SWIPE_MAX);
            let armed = swipe.abs() >= crate::model::SWIPE_TRIGGER;
            div()
                .id(SharedString::from(format!("msg-{id}")))
                .w_full()
                .relative()
                .flex()
                .items_end()
                .gap(px(8.))
                .when(out, |d| d.justify_end())
                .on_mouse_down(MouseButton::Left, move |e, _, cx| {
                    let x = crate::zoom::unscale(e.position.x.to_f64() as f32);
                    m1.update(cx, |m, cx| {
                        m.swipe = None;
                        m.swipe_to(&id1, x, cx);
                    });
                })
                .on_mouse_move(move |e: &MouseMoveEvent, _, cx| {
                    if e.pressed_button != Some(MouseButton::Left) {
                        return;
                    }
                    let x = crate::zoom::unscale(e.position.x.to_f64() as f32);
                    m2.update(cx, |m, cx| {
                        if m.swipe.as_ref().is_some_and(|s| s.id == id2) {
                            m.swipe_to(&id2, x, cx);
                        }
                    });
                })
                .on_mouse_up(MouseButton::Left, move |_, _, cx| m3.update(cx, |m, cx| m.end_swipe(cx)))
                .on_mouse_up_out(MouseButton::Left, move |_, _, cx| m4.update(cx, |m, cx| m.end_swipe(cx)))
                .on_scroll(move |e: &ScrollEvent, _, cx| {
                    let ScrollDelta::Pixels(d) = e.delta else { return };
                    let (dx, dy) = (d.x.to_f64() as f32, d.y.to_f64() as f32);
                    match e.touch_phase {
                        TouchPhase::Ended => m5.update(cx, |m, cx| m.end_swipe(cx)),
                        phase if dx.abs() > dy.abs() * 1.5 => {
                            m5.update(cx, |m, cx| m.swipe_by(&id3, crate::zoom::unscale(dx), phase == TouchPhase::Started, cx))
                        }
                        _ => {}
                    }
                })
                .context_menu(move |menu, window, cx| {
                    let (model, id, copy) = (model.clone(), id4.clone(), copy.clone());
                    let (rmodel, rid) = (model.clone(), id.clone());
                    let menu = if can_react {
                        menu.submenu("React", window, cx, move |sub, _, _| {
                            REACTIONS.iter().fold(sub, |sub, (emoji, label)| {
                                let (model, id) = (rmodel.clone(), rid.clone());
                                sub.item(PopupMenuItem::new(format!("{emoji}  {label}")).on_click(move |_, _, cx| {
                                    model.update(cx, |m, cx| m.react(&id, emoji, cx));
                                }))
                            })
                        })
                    } else {
                        menu
                    };
                    menu.item(PopupMenuItem::new("Reply").on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| m.start_reply(&id, cx));
                    }))
                    .item(PopupMenuItem::new("Copy").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string()));
                    }))
                })
                .when(shift > 4., |d| {
                    d.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .when(swipe > 0., |d| d.left(px(inset)))
                            .when(swipe < 0., |d| d.right_0())
                            .flex()
                            .items_center()
                            .text_size(px(16.))
                            .text_color(if armed { t.accent } else { t.text4 })
                            .opacity((shift / crate::model::SWIPE_TRIGGER).min(1.))
                            .child("↩"),
                    )
                })
                .children(face)
                .child(
                    div()
                        .relative()
                        .left(px(swipe))
                        .max_w(relative(0.72))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .when(out, |d| d.items_end())
                        .children(media)
                        .children(bubble)
                        .children(embed),
                )
        })
        .when(!reactions.is_empty(), |d| {
            d.child(div().w_full().flex().when(out, |d| d.justify_end()).px(px(8.)).pl(px(8. + inset)).pt(px(2.)).child(reactions))
        })
        .when(last_of_run, |d| {
            d.child(
                div()
                    .w_full()
                    .flex()
                    .when(out, |d| d.justify_end())
                    .px(px(12.))
                    .pl(px(12. + inset))
                    .pt(px(3.))
                    .text_size(px(11.))
                    .text_color(t.text4)
                    .child(match &receipt {
                        Some(r) => SharedString::from(format!("{time} · {r}")),
                        None => time,
                    }),
            )
        })
}

fn email_card(t: &Theme, msg: &Message, body: SharedString, first: bool, last: bool) -> impl IntoElement {
    let subject = msg.subject.clone().unwrap_or_default();
    let html = msg.html.clone().filter(|_| last);
    div()
        .w_full()
        .pt(px(if first { 24. } else { 16. }))
        .flex()
        .flex_col()
        .gap(px(16.))
        // The subject heads the thread once, as the mail's title.
        .when(first && !subject.is_empty(), |d| {
            d.child(div().text_size(px(20.)).line_height(px(26.)).font_weight(FontWeight::SEMIBOLD).child(subject))
        })
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.))
                .pb(px(16.))
                .when(!last, |d| d.border_b_1().border_color(t.divider))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(avatar(t, &msg.sender_name, &msg.sender_handle, 30., None))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(5.))
                                        .min_w_0()
                                        .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(crate::format::sender_name(&msg.sender_name)))
                                        .child(div().min_w_0().truncate().text_color(t.text3).child(crate::format::display_name(&msg.sender_handle).into_owned())),
                                )
                                .child(div().text_size(px(11.5)).text_color(t.text3).truncate().child(format::full(msg.sent_at))),
                        )
                        .when(!body.trim().is_empty(), |d| {
                            let text = body.to_string();
                            d.child(crate::components::with_a11y(
                                div()
                                    .id(SharedString::from(format!("copy-mail-{}", msg.id)))
                                    .flex_none()
                                    .h(px(24.))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(6.))
                                    .text_size(px(11.5))
                                    .text_color(t.text3)
                                    .hover(|s| s.bg(t.hover).text_color(t.text))
                                    .cursor_pointer()
                                    .child("Copy text")
                                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
                                t,
                                "Copy the text of this message",
                            ))
                        }),
                )
                .child(
                    div()
                        .pl(px(40.))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(match html {
                            Some(h) => gpui_kit::component::text::TextView::html(SharedString::from(format!("html-{}", msg.id)), h)
                                .selectable(true)
                                // Show where a link really goes before it is clicked.
                                .link_tooltip(|href, w, cx| gpui_kit::component::tooltip::Tooltip::new(href.clone()).build(w, cx))
                                .text_size(px(13.5))
                                .into_any_element(),
                            // Selectable, so the text can be copied with the mouse and ⌘C.
                            None => div()
                                .text_size(px(13.5))
                                .line_height(px(21.5))
                                .text_color(t.text)
                                .child(gpui_kit::base::SelectableText::new(SharedString::from(format!("body-{}", msg.id)), body))
                                .into_any_element(),
                        })
                        .children(crate::media::attachments(t, &msg.id, &msg.attachments, false)),
                ),
        )
}

#[cfg(test)]
mod paste_tests {
    use ::core::prelude::v1::test;

    use super::paste_path;
    use std::path::{Path, PathBuf};

    #[test]
    fn images_pasted_in_the_same_second_get_distinct_names() {
        let dir = Path::new("/tmp/x");
        let free = paste_path(dir, "2026-01-01 at 10.00.00", "png", |_| false);
        assert_eq!(free, dir.join("Pasted image 2026-01-01 at 10.00.00.png"));
        let taken: Vec<PathBuf> = vec![free.clone(), dir.join("Pasted image 2026-01-01 at 10.00.00 2.png")];
        let next = paste_path(dir, "2026-01-01 at 10.00.00", "png", |p| taken.iter().any(|t| t == p));
        assert_eq!(next, dir.join("Pasted image 2026-01-01 at 10.00.00 3.png"));
    }
}
