use std::time::Duration;

use birdsong_core::{AccountKind, FeedFilter, FeedItem, Message, text};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use gpui_kit::prelude::*;
use gpui_kit::component::Sizable;

use crate::calendar::{CalendarView, CalendarViewEvent};
use crate::accounts::{AccountsEvent, AccountsUi, OpenAccounts, ShowOnboarding};
use crate::avatar::avatar;
use crate::model::SWIPE_MAX;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use crate::format;
use crate::model::{Mode, Model, ModelEvent, Tab};
use crate::palette::{Command, Palette, PaletteEvent, Scope};
use crate::sources::SourceInfo;
use crate::theme::{Theme, hex, sender_color, tint};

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
        ShowUnread,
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
    ]);
}

pub struct Workspace {
    model: Entity<Model>,
    search: Entity<InputState>,
    composer: Entity<TextareaState>,
    pub(crate) outbox_edit: Option<(String, Entity<TextareaState>)>,
    keyboard_nav: bool,
    content_gen: std::cell::Cell<(u64, u64)>,
    thread_list: ListState,
    thread_key: Option<(String, usize)>,
    list_scroll: UniformListScrollHandle,
    focus: FocusHandle,
    list_focus: FocusHandle,
    palette: Option<Entity<Palette>>,
    calendar: Entity<CalendarView>,
    pub(crate) accounts: Entity<AccountsUi>,
    toast: Option<(String, u64)>,
    toast_gen: u64,
    list_width: f32,
    drag_origin: Option<(f32, f32)>,
    assistant_view: Entity<crate::assistant::AssistantView>,
    _subs: Vec<Subscription>,
}

const ROW_HEIGHT: f32 = 58.0;

impl Workspace {
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search or ask"));
        let composer = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder("Message"));
        let mut subs = vec![];
        subs.push(cx.subscribe(&search, |this, s, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let text = s.read(cx).value().to_string();
                this.model.update(cx, |m, cx| m.set_search(text, cx));
            }
        }));
        subs.push(cx.subscribe_in(&composer, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { secondary: false, shift: false } = ev {
                this.send(window, cx);
            }
        }));
        subs.push(cx.subscribe_in(&model, window, |this, _, ev: &ModelEvent, window, cx| match ev {
            ModelEvent::Reselected => {
                if this.model.read(cx).mode == Mode::Inbox {
                    this.composer.update(cx, |s, cx| s.focus(window, cx));
                }
            }
            ModelEvent::SelectionChanged => {
                this.reveal_selection(cx);
                this.composer.update(cx, |s, cx| s.set_value("", window, cx));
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
            this.sync_thread(cx);
            if this.focus.is_focused(window) && this.palette.is_none() && this.model.read(cx).mode == Mode::Inbox {
                window.focus(&this.list_focus, cx);
            }
            cx.notify();
        }));
        subs.push(cx.on_focus_lost(window, |this, window, cx| {
            let target = if this.palette.is_none() && this.model.read(cx).mode == Mode::Inbox { &this.list_focus } else { &this.focus };
            window.focus(target, cx);
        }));
        let calendar = cx.new(|cx| CalendarView::new(model.clone(), cx));
        subs.push(cx.observe(&calendar, |_, _, cx| cx.notify()));
        subs.push(cx.subscribe(&calendar, |this, _, ev: &CalendarViewEvent, cx| match ev {
            CalendarViewEvent::Ask(prompt) => crate::assistant::ask(&this.model, prompt, cx),
        }));
        let assistant_view = cx.new(|cx| crate::assistant::AssistantView::new(model.clone(), window, cx));
        let accounts = cx.new(|cx| AccountsUi::new(model.clone(), cx));
        subs.push(cx.subscribe_in(&accounts, window, |this, _, ev: &AccountsEvent, window, cx| match ev {
            AccountsEvent::Closed => window.focus(&this.list_focus, cx),
        }));
        let list_focus = cx.focus_handle();
        window.focus(&list_focus, cx);
        Self {
            model,
            search,
            composer,
            outbox_edit: None,
            keyboard_nav: false,
            content_gen: std::cell::Cell::new((0, 0)),
            thread_list: ListState::new(0, ListAlignment::Bottom, px(800.)),
            thread_key: None,
            list_scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            list_focus,
            palette: None,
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

    fn sync_thread(&mut self, cx: &mut Context<Self>) {
        let m = self.model.read(cx);
        let key = m.thread.as_ref().map(|(c, msgs)| (c.id.clone(), msgs.len()));
        if key == self.thread_key {
            return;
        }
        let same_conv = matches!((&key, &self.thread_key), (Some(a), Some(b)) if a.0 == b.0);
        let count = key.as_ref().map_or(0, |k| k.1);
        if same_conv && let Some((_, old)) = self.thread_key {
            if count >= old {
                self.thread_list.splice(old..old, count - old);
            } else {
                self.thread_list.reset(count);
            }
        } else {
            self.thread_list.reset(count);
            self.model.update(cx, |m, _| m.mark_read_if_needed());
        }
        self.thread_key = key;
    }

    fn reveal_selection(&mut self, cx: &mut Context<Self>) {
        let m = self.model.read(cx);
        if let Some(sel) = &m.selected
            && let Some(ix) = m.items.iter().position(|i| &i.conversation.id == sel)
        {
            self.list_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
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
        if let Some(open) = &self.palette {
            let same = open.read(cx).scope() == scope;
            self.close_palette(window, cx);
            if same {
                return;
            }
        }
        let model = self.model.clone();
        let palette = cx.new(|cx| Palette::new(model, scope, window, cx));
        self._subs.push(cx.subscribe_in(&palette, window, |this, _, ev: &PaletteEvent, window, cx| match ev {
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
        window.focus(&self.list_focus, cx);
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
                self.model.update(cx, |m, cx| {
                    if !m.items.iter().any(|i| i.conversation.id == id) {
                        m.account_filter = None;
                        m.filter = FeedFilter::All;
                        m.set_tab(Tab::Chats, cx);
                    }
                    m.mode = Mode::Inbox;
                    m.select(&id, cx);
                });
                self.composer.update(cx, |s, cx| s.focus(window, cx));
            }
            Command::OpenSession(id) => crate::assistant::open_session(&self.model, &id, cx),
            Command::Tab(t) => self.model.update(cx, |m, cx| m.set_tab(t, cx)),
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
            Command::Archive => self.model.update(cx, |m, cx| m.toggle_archived(cx)),
            Command::ToggleRead => self.model.update(cx, |m, cx| m.toggle_read(cx)),
            Command::Mute => self.model.update(cx, |m, cx| m.toggle_muted(cx)),
            Command::Calendar => self.open_calendar(cx),
            Command::NewAsk => crate::assistant::new_ask(&self.model, cx),
            Command::Search => {
                self.model.update(cx, |m, cx| {
                    m.mode = Mode::Inbox;
                    cx.notify();
                });
                self.search.update(cx, |s, cx| s.focus(window, cx));
            }
            Command::Accounts => self.accounts.update(cx, |a, cx| a.open_accounts(window, cx)),
            Command::Connect => self.accounts.update(cx, |a, cx| a.show_onboarding(1, window, cx)),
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
        const KEYS: [&str; 6] = ["new", "inbox", "unread", "drafts", "archived", "calendar"];
        let m = self.model.read(cx);
        let current = match (m.outbox_open, m.mode, m.filter) {
            (true, _, _) => "drafts",
            (_, Mode::Assistant, _) => "new",
            (_, Mode::Calendar, _) => "calendar",
            (_, _, FeedFilter::Unread) => "unread",
            (_, _, FeedFilter::Archived) => "archived",
            _ => "inbox",
        };
        let index = KEYS.iter().position(|k| *k == current).unwrap_or(1) as isize;
        let Some(&next) = KEYS.get((index + offset).clamp(0, KEYS.len() as isize - 1) as usize) else { return };
        if next == current {
            return;
        }
        self.model.update(cx, |m, _| m.outbox_open = false);
        match next {
            "new" => self.run(Command::NewAsk, window, cx),
            "unread" => self.run(Command::Filter(FeedFilter::Unread), window, cx),
            "drafts" => self.run(Command::Approvals, window, cx),
            "archived" => self.run(Command::Filter(FeedFilter::Archived), window, cx),
            "calendar" => self.open_calendar(cx),
            _ => {
                self.run(Command::Filter(FeedFilter::All), window, cx);
                self.run(Command::Tab(Tab::Inbox), window, cx);
            }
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
                return !m.is_searching();
            }
            cx.notify();
            true
        });
        if !handled {
            self.search.update(cx, |s, cx| s.set_value("", window, cx));
            self.model.update(cx, |m, cx| m.set_search(String::new(), cx));
        }
        window.focus(&self.list_focus, cx);
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .bg(t.page)
            .text_color(t.text)
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .on_action(|_: &crate::CloseWindow, w: &mut Window, _: &mut App| w.remove_window())
            .on_action(cx.listener(|this, _: &OpenPalette, w, cx| this.open_palette(Scope::All, w, cx)))
            .on_action(cx.listener(|this, _: &ChatSwitcher, w, cx| this.open_palette(Scope::Chats, w, cx)))
            .on_action(cx.listener(|this, _: &AgentSwitcher, w, cx| this.open_palette(Scope::Agent, w, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, w, cx| {
                this.model.update(cx, |m, cx| {
                    m.mode = Mode::Inbox;
                    cx.notify();
                });
                this.search.update(cx, |s, cx| s.focus(w, cx));
            }))
            .on_action(cx.listener(|this, _: &NextChat, _, cx| {
                this.keyboard_nav = true;
                this.model.update(cx, |m, cx| m.select_adjacent(1, cx))
            }))
            .on_action(cx.listener(|this, _: &OpenNextChat, _, cx| this.model.update(cx, |m, cx| m.select_adjacent(1, cx))))
            .on_action(cx.listener(|this, _: &OpenPrevChat, _, cx| this.model.update(cx, |m, cx| m.select_adjacent(-1, cx))))
            .on_action(cx.listener(|this, _: &PrevChat, _, cx| {
                this.keyboard_nav = true;
                this.model.update(cx, |m, cx| m.select_adjacent(-1, cx))
            }))
            .on_action(cx.listener(|this, _: &Archive, _, cx| this.model.update(cx, |m, cx| m.toggle_archived(cx))))
            .on_action(cx.listener(|this, _: &ToggleRead, _, cx| this.model.update(cx, |m, cx| m.toggle_read(cx))))
            .on_action(cx.listener(|this, _: &Mute, _, cx| this.model.update(cx, |m, cx| m.toggle_muted(cx))))
            .on_action(cx.listener(|this, _: &Reply, w, cx| this.composer.update(cx, |s, cx| s.focus(w, cx))))
            .on_action(cx.listener(|this, _: &ToggleSidebar, w, cx| this.run(Command::ToggleSidebar, w, cx)))
            .on_action(cx.listener(|this, _: &OpenApprovals, w, cx| this.run(Command::Approvals, w, cx)))
            .on_action(cx.listener(|this, _: &GoInbox, w, cx| {
                this.run(Command::Filter(FeedFilter::All), w, cx);
                this.run(Command::Tab(Tab::Inbox), w, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowUnread, w, cx| this.run(Command::Filter(FeedFilter::Unread), w, cx)))
            .on_action(cx.listener(|this, _: &ShowArchived, w, cx| this.run(Command::Filter(FeedFilter::Archived), w, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, w, cx| this.dismiss(w, cx)))
            .on_action(cx.listener(|this, _: &GoCalendar, _, cx| this.open_calendar(cx)))
            .on_action(cx.listener(|this, _: &crate::keymap::NextSection, w, cx| this.cycle_section(1, w, cx)))
            .on_action(cx.listener(|this, _: &crate::keymap::PrevSection, w, cx| this.cycle_section(-1, w, cx)))
            .map(|d| crate::assistant::on_actions(d, self.model.clone()))
            .on_action(cx.listener(|this, _: &OpenAccounts, w, cx| this.accounts.update(cx, |a, cx| a.open_accounts(w, cx))))
            .on_action(cx.listener(|this, _: &ShowOnboarding, w, cx| this.accounts.update(cx, |a, cx| a.show_onboarding(0, w, cx))))
            .when(!sidebar_hidden, |d| d.child(self.render_sidebar(&t, cx)))
            .child(div().flex_1().h_full().min_w_0().child(body))
            .when(outbox_open, |d| d.child(self.render_outbox(&t, cx)))
            .when_some(self.palette.clone(), |d, p| {
                d.child(
                    div()
                        .id("scrim")
                        .absolute()
                        .inset_0()
                        .bg(t.scrim)
                        .on_click(cx.listener(|this, _, w, cx| this.close_palette(w, cx)))
                        .flex()
                        .justify_center()
                        .pt(px(90.))
                        .child(div().id("palette-wrap").on_click(|_, _, cx| cx.stop_propagation()).child(p)),
                )
            })
            .child(self.accounts.clone())
            .children(crate::media::viewer_overlay(cx))
            .children(crate::shortcuts::overlay(cx))
            .when_some(error, |d, e| d.child(self.render_banner(&t, e, true, cx)))
            .when_some(self.toast.clone(), |d, (text, _)| d.child(self.render_banner(&t, text, false, cx)))
    }
}

impl Workspace {
    fn render_banner(&self, t: &Theme, text: String, error: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div().absolute().bottom(px(18.)).left_0().right_0().flex().justify_center().child(
            div()
                .id("banner")
                .px(px(14.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(if error { t.destructive } else { t.primary })
                .text_color(t.primary_fg)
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
        let (live, failing) = m.live_summary();
        let inbox_on = m.mode == Mode::Inbox && m.filter == FeedFilter::All && m.account_filter.is_none();
        let pending = m.pending_outbox().count();
        let accounts: Vec<(String, String, String)> =
            m.statuses.iter().map(|s| (s.account.id.clone(), s.account.label.clone(), s.account.color_hex.clone())).collect();
        let account_filter = m.account_filter.clone();
        let row = |id: &'static str, label: &'static str, on: bool, trailing: Option<AnyElement>| {
            div()
                .id(id)
                .h(px(30.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(9.))
                .rounded(px(6.))
                .text_size(px(13.5))
                .text_color(if on { t.text } else { t.text2 })
                .when(on, |d| d.bg(t.selected))
                .hover(|s| s.bg(t.hover))
                .cursor_pointer()
                .child(div().flex_1().child(label))
                .children(trailing)
        };
        let count = |n: usize| div().text_size(px(11.5)).text_color(t.text3).child(n.to_string()).into_any_element();
        div()
            .w(px(240.))
            .h_full()
            .flex()
            .flex_col()
            .flex_none()
            .bg(t.sidebar)
            .relative()
            .border_r_1()
            .border_color(t.divider)
            .px(px(8.))
            .pb(px(8.))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(120.))
                    .child(crate::pixels::backdrop(crate::pixels::Pattern::Sidebar, t.sidebar, t.text, if t.dark { 0.13 } else { 0.09 })),
            )
            .child(
                div()
                    .window_control_area(WindowControlArea::Drag)
                    .pt(px(40.))
                    .pb(px(12.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(crate::quill::mark(15., t.text))
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child("Birdsong")),
            )
            .child(crate::assistant::sidebar_new_ask(&self.model, t, cx))
            .child(
                row("nav-inbox", "Inbox", inbox_on, (m.inbox_count > 0).then(|| count(m.inbox_count)))
                    .on_click(cx.listener(|this, _, w, cx| this.run(Command::Tab(Tab::Inbox), w, cx))),
            )
            .child(
                row(
                    "nav-unread",
                    "Unread",
                    m.mode == Mode::Inbox && m.filter == FeedFilter::Unread,
                    (m.unread_total > 0).then(|| count(m.unread_total as usize)),
                )
                .on_click(cx.listener(|this, _, w, cx| this.run(Command::Filter(FeedFilter::Unread), w, cx))),
            )
            .child(
                row(
                    "nav-drafts",
                    "Drafts to approve",
                    false,
                    (pending > 0).then(|| {
                        div()
                            .px(px(6.))
                            .rounded(px(5.))
                            .bg(tint("#B7791F", 0.12))
                            .text_color(t.amber)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(pending.to_string())
                            .into_any_element()
                    }),
                )
                .on_click(cx.listener(|this, _, w, cx| this.run(Command::Approvals, w, cx))),
            )
            .child(
                row("nav-archive", "Archive", m.mode == Mode::Inbox && m.filter == FeedFilter::Archived, None)
                    .on_click(cx.listener(|this, _, w, cx| this.run(Command::Filter(FeedFilter::Archived), w, cx))),
            )
            .child(crate::assistant::sidebar_history(&self.model, t, cx))
            .child(
                row(
                    "nav-calendar",
                    "Calendar",
                    m.mode == Mode::Calendar,
                    self.calendar.read(cx).next_event_label().map(|n| {
                        div().text_size(px(11.5)).text_color(t.text3).child(n).into_any_element()
                    }),
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_calendar(cx))),
            )
            .child(
                div()
                    .pt(px(20.))
                    .pb(px(6.))
                    .px(px(8.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text4)
                    .child("Accounts"),
            )
            .child(div().id("accounts").flex_1().overflow_y_scroll().children(accounts.into_iter().map(
                |(id, label, color)| {
                    let on = account_filter.as_deref() == Some(id.as_str());
                    let target = id.clone();
                    div()
                        .id(SharedString::from(format!("acct-{id}")))
                        .h(px(28.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .rounded(px(6.))
                        .text_size(px(13.))
                        .text_color(if on { t.text } else { t.text2 })
                        .when(on, |d| d.bg(t.selected))
                        .hover(|s| s.bg(t.hover))
                        .cursor_pointer()
                        .child(div().size(px(7.)).rounded_full().bg(hex(&color)))
                        .child(div().truncate().child(label))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let t = target.clone();
                            this.model.update(cx, |m, cx| {
                                let next = if m.account_filter.as_deref() == Some(t.as_str()) { None } else { Some(t) };
                                m.set_account_filter(next, cx)
                            })
                        }))
                },
            )))
            .child(
                div()
                    .id("sources-status")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, w, cx| this.accounts.update(cx, |a, cx| a.open_accounts(w, cx))))
                    .pt(px(10.))
                    .px(px(6.))
                    .border_t_1()
                    .border_color(t.divider)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().size(px(6.)).rounded_full().bg(if failing == 0 { t.live } else { t.destructive }))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(if failing == 0 { t.text3 } else { t.destructive })
                            .child(if failing == 0 {
                                format!("{live} sources · live")
                            } else {
                                format!("{failing} need attention")
                            }),
                    ),
            )
    }

    fn render_inbox(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = crate::zoom::unscale(window.viewport_size().width.to_f64() as f32);
        let sidebar = if self.model.read(cx).sidebar_hidden { 0. } else { 240. };
        let upper = (viewport - sidebar - 420.).clamp(280., 560.);
        let width = self.list_width.clamp(280., upper);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_toolbar(t, width, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.render_list(t, width, cx))
                    .child(self.render_handle(t, width, upper, cx))
                    .child(self.render_thread(t, cx)),
            )
    }

    fn render_toolbar(&self, t: &Theme, list_width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let m = self.model.read(cx);
        let heading = m.list_heading();
        let waiting = (m.tab == Tab::Inbox && m.filter == FeedFilter::All && m.inbox_count > 0)
            .then(|| format!("{} waiting", m.inbox_count));
        let header = m.selected_conversation().map(|c| {
            let info = m.source_info(c);
            let people = m.participants_line(c);
            let (title, subtitle) = if c.kind == AccountKind::Email {
                (if people.is_empty() { info.name.clone() } else { people }, info.name.clone())
            } else {
                let sub = [info.name.clone(), people].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                (info.title.clone(), sub)
            };
            (title, subtitle, info, c.external_id.clone(), c.unread_count > 0, c.archived, c.muted)
        });
        let pad = if m.sidebar_hidden { 84. } else { 18. };
        div()
            .h(px(52.))
            .flex_none()
            .flex()
            .items_center()
            .window_control_area(WindowControlArea::Drag)
            .child(
                div()
                    .w(px(list_width))
                    .flex_none()
                    .pl(px(pad))
                    .pr(px(10.))
                    .flex()
                    .items_baseline()
                    .gap(px(7.))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(heading))
                    .children(waiting.map(|w| div().text_size(px(12.)).text_color(t.text4).child(w))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl(px(18.))
                    .pr(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .children(header.map(|(title, subtitle, info, handle, unread, archived, muted)| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(avatar(t, &info.title, &handle, 26., Some(&info)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(80.))
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).truncate().child(title))
                                    .child(div().text_size(px(11.5)).text_color(t.text3).truncate().child(subtitle)),
                            )
                            .child(tool_button(t, "tb-summarize", "Summarize", "text-align-start", cx.listener(
                                |this, _, _, cx| crate::assistant::toggle_summary(&this.model, cx),
                            )))
                            .when(info.glyph != "@", |d| d.child(tool_button(t, "tb-suggest", "Suggest a reply", "sparkles", cx.listener(
                                |this, _, _, cx| crate::assistant::suggest_reply(&this.model, cx),
                            ))))
                            .child(tool_button(t, "tb-read", if unread { "Mark read" } else { "Mark unread" }, if unread { "mail-open" } else { "mail" }, cx.listener(
                                |this, _, _, cx| this.model.update(cx, |m, cx| m.toggle_read(cx)),
                            )))
                            .child(tool_button(t, "tb-archive", if archived { "Move to Inbox" } else { "Archive" }, if archived { "inbox" } else { "archive" }, cx.listener(
                                |this, _, _, cx| this.model.update(cx, |m, cx| m.toggle_archived(cx)),
                            )))
                            .child(tool_button(t, "tb-mute", if muted { "Unmute" } else { "Mute" }, if muted { "bell" } else { "bell-off" }, cx.listener(
                                |this, _, _, cx| this.model.update(cx, |m, cx| m.toggle_muted(cx)),
                            )))
                    }))
                    .when(m.selected_conversation().is_none(), |d| d.child(div().flex_1()))
                    .child(
                        div()
                            .w(px(200.))
                            .min_w(px(110.))
                            .flex_shrink(1.)
                            .child(Input::new(&self.search).small().cleanable(true)),
                    ),
            )
    }

    fn render_handle(&self, t: &Theme, width: f32, upper: f32, cx: &mut Context<Self>) -> impl IntoElement {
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
                    )
                    .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                        if let Some((x0, w0)) = this.drag_origin {
                            if ev.pressed_button != Some(MouseButton::Left) {
                                this.drag_origin = None;
                            } else {
                                this.list_width = (w0 + crate::zoom::unscale(ev.position.x.to_f64() as f32) - x0).clamp(280., upper);
                            }
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.drag_origin = None;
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
        let tab = m.tab;
        let tabs = [(Tab::Inbox, "Inbox", m.inbox_count), (Tab::Chats, "Chats", m.chats_unread), (Tab::Mail, "Mail", m.mail_unread)];
        let filtered = m.account_filter.is_some() || m.filter != FeedFilter::All;
        let theme = *t;
        let empty_text = if searching {
            ("No matches".to_string(), format!("Nothing found for “{}”.", m.search.trim()))
        } else if m.filter == FeedFilter::Archived {
            ("Nothing archived".into(), String::new())
        } else if tab == Tab::Inbox {
            ("Nobody is waiting on you".into(), "Conversations leave the inbox once you reply.".into())
        } else {
            ("Nothing here yet".into(), "New messages from every account land here.".into())
        };
        div()
            .id("list-pane")
            .key_context("ConversationList")
            .track_focus(&self.list_focus)
            .w(px(width))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap(px(18.))
                    .px(px(16.))
                    .border_b_1()
                    .border_color(t.divider)
                    .children(tabs.into_iter().map(|(tb, label, n)| {
                        let on = tb == tab && !filtered && !searching;
                        div()
                            .id(label)
                            .h(px(34.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if on { t.text } else { t.text3 })
                            .when(on, |d| d.border_b_2().border_color(t.text))
                            .cursor_pointer()
                            .child(label)
                            .when(n > 0, |d| d.child(div().text_size(px(11.)).text_color(t.text4).child(n.to_string())))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.model.update(cx, |m, cx| m.set_filter(FeedFilter::All, cx));
                                this.run(Command::Tab(tb), w, cx);
                            }))
                    })),
            )
            .child(if empty {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .px(px(24.))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text2).child(empty_text.0))
                    .child(div().text_size(px(13.)).text_color(t.text3).child(empty_text.1))
                    .into_any_element()
            } else {
                let model = self.model.clone();
                uniform_list("conversations", count, move |range, _, cx| {
                    let m = model.read(cx);
                    range
                        .filter_map(|ix| {
                            if m.is_searching() {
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
                .track_scroll(&self.list_scroll)
                .flex_1()
                .into_any_element()
            })
    }

    fn render_thread(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let content = (crate::media::generation(), crate::embeds::generation() ^ crate::zoom::generation().rotate_left(32));
        if self.content_gen.replace(content) != content {
            self.thread_list.remeasure();
        }
        let m = self.model.read(cx);
        let Some((conv, _)) = m.thread.as_ref() else {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.text4)
                .child(if m.is_loaded() { "Select a conversation" } else { "" })
                .into_any_element();
        };
        let email = conv.kind == AccountKind::Email;
        let model = self.model.clone();
        let theme = *t;
        let thread = list(self.thread_list.clone(), move |ix, _, cx| {
            let m = model.read(cx);
            let Some((c, msgs)) = m.thread.as_ref() else { return div().into_any_element() };
            let Some(msg) = msgs.get(ix) else { return div().into_any_element() };
            let prev = ix.checked_sub(1).and_then(|p| msgs.get(p));
            let next = msgs.get(ix + 1);
            if c.kind == AccountKind::Email {
                email_card(&theme, msg, ix + 1 == msgs.len()).into_any_element()
            } else {
                let receipt = (msgs.iter().rposition(|m| m.outbound) == Some(ix)).then(|| receipt_label(msg.receipt)).flatten();
                let swipe = m.swipe.as_ref().filter(|s| s.id == msg.id).map_or(0., |s| s.dx);
                let replying = m.reply_to.as_ref().is_some_and(|r| r.id == msg.id);
                let look = BubbleLook { group: c.participants.len() > 2, swipe, receipt, replying };
                chat_bubble(&theme, msg, prev, next, look, model.clone()).into_any_element()
            }
        })
        .flex_1()
        .px(px(if email { 28. } else { 22. }))
        .pb(px(10.));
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
            .when(!email, |d| d.child(crate::pixels::backdrop(crate::pixels::Pattern::Chat, t.page, t.text, if t.dark { 0.11 } else { 0.07 })))
            .child(crate::assistant::summary_card(&self.model, t, cx))
            .child(thread)
            .child(
                div()
                    .key_context("Composer")
                    .on_action(cx.listener(|this, _: &SendMessage, w, cx| this.send(w, cx)))
                    .flex_none()
                    .px(px(18.))
                    .pb(px(16.))
                    .pt(px(6.))
                    .capture_action(cx.listener(|this, _: &gpui_kit::component::input::Paste, _, cx| {
                        if this.paste_files(cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .child(crate::assistant::suggestion_bar(&self.model, &self.composer, t, cx))
                    .children(self.reply_banner(t, cx))
                    .children(self.attachment_tray(t, cx))
                    .child(
                        div()
                            .rounded(px(12.))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.page)
                            .px(px(4.))
                            .py(px(2.))
                            .flex()
                            .items_end()
                            .gap(px(2.))
                            .child(
                                div()
                                    .id("attach")
                                    .flex_none()
                                    .mb(px(5.))
                                    .size(px(26.))
                                    .rounded(px(13.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(17.))
                                    .text_color(t.text3)
                                    .hover(|s| s.bg(t.hover).text_color(t.text))
                                    .cursor_pointer()
                                    .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new("Attach a photo or file").build(w, cx))
                                    .child("+")
                                    .on_click(cx.listener(|this, _, _, cx| this.pick_files(cx))),
                            )
                            .child(div().flex_1().min_w_0().child(Textarea::new(&self.composer).appearance(false))),
                    ),
            )
            .into_any_element()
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
                    let path = dir.join(format!("Pasted image {}.{ext}", chrono::Local::now().format("%Y-%m-%d at %H.%M.%S")));
                    if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&path, &img.bytes).is_ok() {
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
            let image = matches!(
                path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
                Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "tiff" | "bmp")
            );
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
                    div()
                        .id(SharedString::from(format!("detach-{i}")))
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
        let who = if r.outbound { "yourself".to_string() } else { r.sender_name.clone() };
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
                .border_color(t.primary)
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
                        .children(note.map(|n| div().text_size(px(11.)).text_color(t.text4).child(n))),
                )
                .child(
                    div()
                        .id("cancel-reply")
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
        let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10));
        state.update(cx, |s, cx| {
            s.set_value(body, window, cx);
            s.focus(window, cx);
        });
        self.outbox_edit = Some((id, state));
        cx.notify();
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
        let unchanged = self.model.read(cx).pending_outbox().any(|i| i.id == id && i.body == body);
        if !body.is_empty() && !unchanged {
            self.model.update(cx, |m, cx| m.edit_draft(&id, &body, cx));
        }
        cx.notify();
    }

    fn render_outbox(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let editing = self.outbox_edit.clone();
        let m = self.model.read(cx);
        let items: Vec<_> = m.pending_outbox().cloned().collect();
        div()
            .id("outbox-scrim")
            .absolute()
            .inset_0()
            .bg(t.scrim)
            .flex()
            .justify_center()
            .items_start()
            .pt(px(70.))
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
                    .w(px(560.))
                    .max_h(px(620.))
                    .overflow_y_scroll()
                    .rounded(px(14.))
                    .bg(t.raised)
                    .border_1()
                    .border_color(t.border)
                    .shadow_2xl()
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Drafts to approve"))
                    .when(items.is_empty(), |d| d.child(div().text_color(t.text3).child("Nothing waiting. Drafts the assistant writes land here.")))
                    .children(items.into_iter().map(|item| {
                        let (approve_id, reject_id) = (item.id.clone(), item.id.clone());
                        let (edit_id, edit_body) = (item.id.clone(), item.body.clone());
                        let editor = editing.as_ref().filter(|(id, _)| *id == item.id).map(|(_, s)| s.clone());
                        let is_editing = editor.is_some();
                        div()
                            .p(px(12.))
                            .rounded(px(10.))
                            .bg(t.field)
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .text_size(px(12.))
                                    .text_color(t.text3)
                                    .child(item.network.clone().unwrap_or_else(|| "Message".into()))
                                    .child("·")
                                    .child(div().truncate().child(item.conversation_title.clone())),
                            )
                            .map(|d| match editor {
                                Some(state) => d.child(
                                    div().rounded(px(8.)).bg(t.raised).px(px(8.)).py(px(6.)).child(Textarea::new(&state).appearance(false)),
                                ),
                                None => d.child(div().text_size(px(13.)).child(item.body.clone())),
                            })
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(8.))
                                    .when(is_editing, |d| {
                                        d.child(pill_button(t, SharedString::from(format!("cancel-{}", item.id)), "Cancel", false, cx.listener(
                                            |this, _, _, cx| {
                                                this.outbox_edit = None;
                                                cx.notify();
                                            },
                                        )))
                                        .child(pill_button(t, SharedString::from(format!("save-{}", item.id)), "Save", true, cx.listener(
                                            |this, _, _, cx| this.save_edit(cx),
                                        )))
                                    })
                                    .when(!is_editing, |d| d.child(pill_button(t, SharedString::from(format!("edit-{}", item.id)), "Edit", false, cx.listener(
                                        move |this, _, w, cx| this.begin_edit(edit_id.clone(), edit_body.clone(), w, cx),
                                    ))))
                                    .when(!is_editing, |d| d.child(pill_button(t, SharedString::from(format!("rej-{}", item.id)), "Discard", false, cx.listener(
                                        move |this, _, _, cx| {
                                            let id = reject_id.clone();
                                            this.model.update(cx, |m, cx| m.reject(&id, cx))
                                        },
                                    ))))
                                    .when(!is_editing, |d| {
                                        d.child(pill_button(t, SharedString::from(format!("ok-{}", item.id)), "Approve & send", true, cx.listener(
                                            move |this, _, _, cx| {
                                                let id = approve_id.clone();
                                                this.model.update(cx, |m, cx| m.approve(id, cx))
                                            },
                                        )))
                                    }),
                            )
                    })),
            )
    }
}

fn tool_button(
    t: &Theme,
    id: &'static str,
    label: &'static str,
    icon: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_none()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .text_color(t.text2)
        .hover(|s| s.bg(t.hover).text_color(t.text))
        .cursor_pointer()
        .child(svg().path(format!("icons/{icon}.svg")).size(px(15.)).text_color(t.text2))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx))
        .on_click(on_click)
}

fn pill_button(
    t: &Theme,
    id: SharedString,
    label: &'static str,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(12.))
        .h(px(28.))
        .flex()
        .items_center()
        .rounded(px(8.))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .when(primary, |d| d.bg(t.primary).text_color(t.primary_fg))
        .when(!primary, |d| d.border_1().border_color(t.border).text_color(t.text2).hover(|s| s.bg(t.hover)))
        .cursor_pointer()
        .child(label)
        .on_click(on_click)
}

fn conversation_row(t: &Theme, item: &FeedItem, selected: bool, model: Entity<Model>) -> impl IntoElement {
    let c = &item.conversation;
    let info = SourceInfo::of_item(item);
    let unread = c.unread_count > 0;
    let body = text::plain(&item.preview);
    let (_, preview) = text::split_reply(&body);
    let preview = if item.preview_sender.is_empty() { preview.to_string() } else { format!("{}: {preview}", item.preview_sender) };
    let id = c.id.clone();
    div()
        .id(SharedString::from(c.id.clone()))
        .h(px(ROW_HEIGHT))
        .w_full()
        .flex()
        .items_start()
        .gap(px(11.))
        .pl(px(18.))
        .pr(px(14.))
        .pt(px(10.))
        .relative()
        .border_b_1()
        .border_color(t.divider)
        .when(selected, |d| d.bg(t.selected))
        .when(!selected, |d| d.hover(|s| s.bg(t.hover)))
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            let id = id.clone();
            model.update(cx, |m, cx| m.select(&id, cx));
        })
        .when(unread && !selected, |d| {
            d.child(div().absolute().left(px(7.)).top(px(24.)).size(px(5.)).rounded_full().bg(t.text))
        })
        .when(selected, |d| d.child(div().absolute().left_0().top(px(9.)).bottom(px(9.)).w(px(2.)).bg(t.text)))
        .child(avatar(t, &info.title, &c.external_id, 30., None))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .font_weight(if unread { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                .text_color(if unread { t.text } else { t.text2 })
                                .child(info.title.clone()),
                        )
                        .child(
                            div()
                                .size(px(12.))
                                .flex_none()
                                .rounded(px(3.5))
                                .bg(if c.kind == AccountKind::Email { t.text4 } else { hex(&info.color) })
                                .opacity(0.85)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(7.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(gpui_kit::white())
                                .child(info.glyph),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.5))
                                .text_color(if unread { t.text2 } else { t.text4 })
                                .child(format::inbox_label(c.last_activity)),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(if unread { t.text2 } else { t.text3 })
                        .child(preview),
                ),
        )
}

fn search_row(t: &Theme, h: &birdsong_core::SearchHit, selected: bool, model: Entity<Model>) -> impl IntoElement {
    let id = h.message.conversation_id.clone();
    let title = h.conversation_title.rsplit(" · ").next().unwrap_or(&h.conversation_title).to_string();
    div()
        .id(SharedString::from(format!("hit-{}", h.message.id)))
        .w_full()
        .h(px(ROW_HEIGHT))
        .px(px(16.))
        .pt(px(9.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .border_b_1()
        .border_color(t.divider)
        .when(selected, |d| d.bg(t.selected))
        .hover(|s| s.bg(t.hover))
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
                .child(div().text_size(px(11.5)).text_color(t.text3).child(format::inbox_label(h.message.sent_at))),
        )
        .child(
            div()
                .truncate()
                .text_size(px(12.5))
                .text_color(t.text2)
                .child(format!("{}: {}", h.message.sender_name, text::plain(&h.message.body).replace('\n', " "))),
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
    swipe: f32,
    receipt: Option<String>,
    replying: bool,
}

fn chat_bubble(t: &Theme, msg: &Message, prev: Option<&Message>, next: Option<&Message>, look: BubbleLook, model: Entity<Model>) -> impl IntoElement {
    let BubbleLook { group, swipe, receipt, replying } = look;
    let out = msg.outbound;
    let new_day = prev.is_none_or(|p| !format::same_day(p.sent_at, msg.sent_at));
    let first_of_run = new_day || prev.is_none_or(|p| p.sender_handle != msg.sender_handle || msg.sent_at - p.sent_at > 300_000);
    let last_of_run = receipt.is_some() || next.is_none_or(|n| n.sender_handle != msg.sender_handle || n.sent_at - msg.sent_at > 300_000);
    let body = text::plain(&msg.body);
    let (quote, rest) = text::split_reply(&body);
    let (quote, rest) = (quote.map(str::to_string), rest.to_string());
    let reactions = msg.reactions.join(" ");
    let show_body = crate::media::shows_body(&rest, &msg.attachments);
    let media = crate::media::attachments(t, &msg.id, &msg.attachments, false);
    let embed = crate::embeds::card(t, &msg.id, &rest, out);
    let face = (group && !out).then(|| {
        if last_of_run {
            avatar(t, &msg.sender_name, &msg.sender_handle, 26., None).into_any_element()
        } else {
            div().w(px(26.)).flex_none().into_any_element()
        }
    });
    let inset = if face.is_some() { 34. } else { 0. };
    let copy = rest.clone();
    let bubble = (show_body || quote.is_some()).then(|| {
        div()
            .px(px(12.))
            .py(px(7.))
            .rounded(px(16.))
            .bg(if out { t.bubble_out } else { t.bubble_in })
            .when(replying, |d| d.border_2().border_color(t.primary))
            .text_color(if out { t.bubble_out_text } else { t.text })
            .text_size(px(13.5))
            .line_height(px(19.))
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
        .pt(px(if first_of_run { 10. } else { 2. }))
        .when(new_day, |d| {
            d.child(
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .py(px(10.))
                    .text_size(px(11.5))
                    .text_color(t.text3)
                    .font_weight(FontWeight::MEDIUM)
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
                    .text_color(sender_color(&msg.sender_handle))
                    .child(msg.sender_name.clone()),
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
                    menu.submenu("React", window, cx, move |sub, _, _| {
                        REACTIONS.iter().fold(sub, |sub, (emoji, label)| {
                            let (model, id) = (rmodel.clone(), rid.clone());
                            sub.item(PopupMenuItem::new(format!("{emoji}  {label}")).on_click(move |_, _, cx| {
                                model.update(cx, |m, cx| m.react(&id, emoji, cx));
                            }))
                        })
                    })
                    .item(PopupMenuItem::new("Reply").on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| m.start_reply(&id, cx));
                    }))
                    .item(PopupMenuItem::new("Copy").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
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
                            .text_color(if armed { t.primary } else { t.text4 })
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
                    .px(px(6.))
                    .pl(px(6. + inset))
                    .pt(px(3.))
                    .text_size(px(10.5))
                    .text_color(t.text4)
                    .child(match &receipt {
                        Some(r) => format!("{} · {r}", format::time(msg.sent_at)),
                        None => format::time(msg.sent_at),
                    }),
            )
        })
}

fn email_card(t: &Theme, msg: &Message, last: bool) -> impl IntoElement {
    let body = text::plain(&msg.body);
    let subject = msg.subject.clone().unwrap_or_default();
    let html = msg.html.clone().filter(|h| last && h.len() < 400_000);
    div()
        .w_full()
        .pt(px(18.))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.))
                .pb(px(18.))
                .border_b_1()
                .border_color(t.divider)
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
                                .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(msg.sender_name.clone()))
                                .child(div().text_size(px(11.5)).text_color(t.text3).truncate().child(msg.sender_handle.clone())),
                        )
                        .child(div().text_size(px(11.5)).text_color(t.text3).child(format::full(msg.sent_at))),
                )
                .when(!subject.is_empty(), |d| d.child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(subject)))
                .child(match html {
                    Some(h) => gpui_kit::component::text::TextView::html(SharedString::from(format!("html-{}", msg.id)), h)
                        .text_size(px(13.5))
                        .into_any_element(),
                    None => div().text_size(px(13.5)).line_height(px(21.)).text_color(t.text).child(body).into_any_element(),
                })
                .children(crate::media::attachments(t, &msg.id, &msg.attachments, false)),
        )
}
