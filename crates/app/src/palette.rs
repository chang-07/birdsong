use birdsong_core::{AccountKind, FeedFilter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use gpui_kit::prelude::*;

use crate::keymap::{KeyBindings, ShortcutAction};
use crate::model::{Mode, Model};
use crate::sources::SourceInfo;
use crate::theme::Theme;

actions!(palette, [Up, Down, Confirm, Close]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", Up, Some("Palette")),
        KeyBinding::new("down", Down, Some("Palette")),
        KeyBinding::new("ctrl-p", Up, Some("Palette")),
        KeyBinding::new("ctrl-n", Down, Some("Palette")),
        KeyBinding::new("enter", Confirm, Some("Palette")),
        KeyBinding::new("escape", Close, Some("Palette")),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    All,
    Chats,
    Agent,
}

#[derive(Clone, Debug)]
pub enum Command {
    Open(String),
    OpenChat(String),
    OpenSession(String),
    View(crate::views::View),
    Filter(FeedFilter),
    Space(Option<birdsong_core::Space>),
    Approvals,
    ToggleSidebar,
    Archive,
    ToggleRead,
    Mute,
    Calendar,
    NewAsk,
    Search,
    Accounts,
    Connect,
    Shortcuts,
    Summarize,
    SuggestReply,
    Ask(String),
}

pub enum PaletteEvent {
    Run(Command),
    Dismiss,
}

impl EventEmitter<PaletteEvent> for Palette {}

struct Entry {
    title: String,
    detail: String,
    command: Command,
}

pub struct Palette {
    model: Entity<Model>,
    scope: Scope,
    chats: Vec<(String, String, String)>,
    input: Entity<InputState>,
    entries: Vec<Entry>,
    index: usize,
    scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

fn hint(cx: &App, action: ShortcutAction) -> String {
    if cx.has_global::<KeyBindings>() { cx.global::<KeyBindings>().hint(action).unwrap_or_default() } else { String::new() }
}

fn actions(m: &Model, cx: &App) -> Vec<Entry> {
    use ShortcutAction as S;
    let e = |title: String, detail: String, command: Command| Entry { title, detail, command };
    let mut out = vec![];
    if m.mode == Mode::Inbox
        && let Some(c) = m.selected_conversation()
    {
        let name = m.items.iter().find(|i| i.conversation.id == c.id).map_or(c.title.clone(), |i| SourceInfo::of_item(i).title);
        // The Birdsong chat is with the assistant itself: nothing to summarize or answer.
        let own = crate::companion::is_companion(&c.account_id);
        if !own {
            out.push(e(format!("Summarize {name}"), hint(cx, S::Summarize), Command::Summarize));
        }
        if !own && c.kind != AccountKind::Email {
            out.push(e("Suggest a reply".into(), hint(cx, S::SuggestReply), Command::SuggestReply));
        }
        out.push(e(if c.unread_count > 0 { "Mark as read" } else { "Mark as unread" }.into(), hint(cx, S::ToggleRead), Command::ToggleRead));
        out.push(e(if c.archived { "Move to Inbox" } else { "Archive" }.into(), hint(cx, S::Archive), Command::Archive));
        out.push(e(if c.muted { "Unmute" } else { "Mute" }.into(), hint(cx, S::Mute), Command::Mute));
    }
    let pending = m.pending_outbox().count();
    out.extend([
        e("New ask".into(), hint(cx, S::NewAsk), Command::NewAsk),
    ]);
    out.extend(crate::views::View::ALL.map(|v| e(format!("Go to {}", v.name()), hint(cx, S::view(v)), Command::View(v))));
    if m.has_spaces() {
        let spaces = [None, Some(birdsong_core::Space::Personal), Some(birdsong_core::Space::Work)];
        out.extend(spaces.into_iter().filter(|s| *s != m.space).map(|s| {
            e(format!("Show {} accounts", s.map_or("all", birdsong_core::Space::name)), String::new(), Command::Space(s))
        }));
    }
    out.extend([
        e("Go to Calendar".into(), hint(cx, S::Calendar), Command::Calendar),
        e(
            "Drafts to approve".into(),
            if pending > 0 { format!("{pending} waiting") } else { hint(cx, S::Approvals) },
            Command::Approvals,
        ),
        e("Search messages".into(), hint(cx, S::Search), Command::Search),
        e("Show archive".into(), hint(cx, S::Archived), Command::Filter(FeedFilter::Archived)),
        e("Accounts".into(), hint(cx, S::Accounts), Command::Accounts),
        e("Connect an account".into(), "Email, Beeper, iMessage".into(), Command::Connect),
        e("Keyboard shortcuts".into(), hint(cx, S::Shortcuts), Command::Shortcuts),
        e("Show / hide sidebar".into(), hint(cx, S::ToggleSidebar), Command::ToggleSidebar),
    ]);
    out
}

fn ranked(q: &str, entries: impl Iterator<Item = Entry>) -> Vec<Entry> {
    let mut scored: Vec<(i64, usize, Entry)> =
        entries.enumerate().filter_map(|(i, e)| fuzzy(q, &e.title).map(|s| (s, i, e))).collect();
    if !q.is_empty() {
        scored.sort_by_key(|(s, i, _)| (std::cmp::Reverse(*s), *i));
    }
    scored.into_iter().take(80).map(|(_, _, e)| e).collect()
}

fn all_chats(store: &birdsong_core::Store) -> Vec<(String, String, String)> {
    let q = birdsong_core::FeedQuery { limit: 600, ..Default::default() };
    store
        .feed(&q)
        .unwrap_or_default()
        .iter()
        .filter(|i| i.conversation.kind != AccountKind::Email)
        .map(|i| {
            let info = SourceInfo::of_item(i);
            (i.conversation.id.clone(), info.title, info.name)
        })
        .collect()
}

pub fn fuzzy(query: &str, text: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let text_l = text.to_lowercase();
    if let Some(pos) = text_l.find(query) {
        return Some(1000 - pos as i64 * 4 - text.len() as i64 / 8);
    }
    let mut score = 0;
    let mut chars = text_l.chars().enumerate();
    let mut last = 0usize;
    for q in query.chars() {
        let (i, _) = chars.by_ref().find(|(_, c)| *c == q)?;
        score -= (i - last) as i64;
        last = i;
    }
    Some(score)
}

impl Palette {
    pub fn new(model: Entity<Model>, scope: Scope, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = match scope {
            Scope::All => "Jump to a conversation or run a command",
            Scope::Chats => "Jump to a chat",
            Scope::Agent => "Jump to an assistant chat, or ask something new",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        input.update(cx, |s, cx| s.focus(window, cx));
        let subs = vec![cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.refilter(cx);
            }
        })];
        if scope != Scope::Agent {
            let store = model.read(cx).store.clone();
            let task = cx.background_executor().spawn(async move { all_chats(&store) });
            cx.spawn(async move |this, cx| {
                let chats = task.await;
                let _ = this.update(cx, |p, cx| {
                    p.chats = chats;
                    p.refilter(cx);
                });
            })
            .detach();
        }
        let mut p =
            Self { model, scope, chats: vec![], input, entries: vec![], index: 0, scroll: UniformListScrollHandle::new(), _subs: subs };
        p.refilter(cx);
        p
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let q = self.input.read(cx).value().trim().to_lowercase();
        let raw = self.input.read(cx).value().trim().to_string();
        self.entries = match self.scope {
            Scope::All => self.all_entries(&q, &raw, cx),
            Scope::Chats => ranked(&q, self.chats.iter().map(|(id, title, net)| Entry {
                title: title.clone(),
                detail: net.clone(),
                command: Command::OpenChat(id.clone()),
            })),
            Scope::Agent => self.agent_entries(&q, &raw, cx),
        };
        self.index = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn agent_entries(&self, q: &str, raw: &str, cx: &App) -> Vec<Entry> {
        let m = self.model.read(cx);
        let a = m.assistant.read(cx);
        let mut out = ranked(
            q,
            a.history.iter().map(|s| Entry {
                title: crate::assistant::session_title(s),
                detail: crate::assistant::short_time(s.updated_at),
                command: Command::OpenSession(s.id.clone()),
            }),
        );
        if raw.is_empty() {
            out.insert(0, Entry { title: "New ask".into(), detail: hint(cx, ShortcutAction::NewAsk), command: Command::NewAsk });
        } else {
            out.push(Entry { title: format!("Ask: {raw}"), detail: "↵".into(), command: Command::Ask(raw.to_string()) });
        }
        out
    }

    fn all_entries(&self, q: &str, raw: &str, cx: &App) -> Vec<Entry> {
        let m = self.model.read(cx);
        let mut scored: Vec<(i64, Entry)> =
            actions(m, cx).into_iter().filter_map(|e| fuzzy(q, &e.title).map(|s| (s + 50, e))).collect();
        for item in m.items.iter().take(400) {
            let info = SourceInfo::of_item(item);
            if let Some(s) = fuzzy(q, &info.title) {
                scored.push((s, Entry { title: info.title, detail: info.name, command: Command::Open(item.conversation.id.clone()) }));
            }
        }
        // Chats outside the list on screen, so a chat can be found from Mail or Archive too.
        if !q.is_empty() {
            for (id, title, net) in self.chats.iter().filter(|(id, _, _)| !m.items.iter().any(|i| &i.conversation.id == id)) {
                if let Some(s) = fuzzy(q, title) {
                    scored.push((s, Entry { title: title.clone(), detail: net.clone(), command: Command::OpenChat(id.clone()) }));
                }
            }
        }
        if q.is_empty() {
            scored.sort_by_key(|(_, e)| !matches!(e.command, Command::Open(_)));
        } else {
            scored.sort_by_key(|e| std::cmp::Reverse(e.0));
        }
        scored.truncate(60);
        let mut out: Vec<Entry> = scored.into_iter().map(|(_, e)| e).collect();
        if !raw.is_empty() {
            out.push(Entry { title: format!("Ask Birdsong: {raw}"), detail: "↵".into(), command: Command::Ask(raw.to_string()) });
        }
        out
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let n = self.entries.len() as isize;
        self.index = ((self.index as isize + by).rem_euclid(n)) as usize;
        self.scroll.scroll_to_item(self.index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(e) = self.entries.get(self.index) {
            cx.emit(PaletteEvent::Run(e.command.clone()));
        }
    }
}

/// How far below the top of the window the palette sits.
pub const TOP: f32 = 90.;

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let vw = crate::zoom::unscale(window.viewport_size().width.to_f64() as f32);
        let vh = crate::zoom::unscale(window.viewport_size().height.to_f64() as f32);
        // The search row, the key row and a margin under the palette stay in the window.
        let rows_max = (vh - TOP - 50. - 36. - 18.).max(48.);
        let rows: Vec<(String, String, bool)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.title.clone(), e.detail.clone(), i == self.index))
            .collect();
        let count = rows.len();
        let entity = cx.entity();
        let shortcuts = cx.try_global::<crate::keymap::KeyBindings>().and_then(|k| k.hint(ShortcutAction::Shortcuts));
        div()
            .key_context("Palette")
            .on_action(cx.listener(|this, _: &Up, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.confirm(cx)))
            .on_action(cx.listener(|_, _: &Close, _, cx| cx.emit(PaletteEvent::Dismiss)))
            .w(px(640f32.min(vw - 32.).max(0.)))
            .rounded(px(12.))
            .bg(t.raised)
            .border_1()
            .border_color(t.border)
            .when(!t.dark, |d| d.shadow_2xl())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(50.))
                    .pl(px(16.))
                    .pr(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(t.divider)
                    .child(svg().path("icons/search.svg").flex_none().size(px(16.)).text_color(t.text3))
                    .child(div().flex_1().min_w_0().text_size(px(14.5)).child(Input::new(&self.input).appearance(false).aria_label("Search")))
                    .child(crate::workspace::kbd(&t, "esc")),
            )
            .child(
                uniform_list("palette-rows", count, move |range, _, _| {
                    range
                        .filter_map(|i| rows.get(i).map(|r| (i, r.clone())))
                        .map(|(i, (title, detail, on))| {
                            let entity = entity.clone();
                            div().w_full().px(px(6.)).child(div()
                                .id(i)
                                .w_full()
                                .h(px(36.))
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .rounded(px(8.))
                                .when(on, |d| d.bg(t.selected))
                                .when(!on, |d| d.hover(|s| s.bg(t.hover)))
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, |p, cx| {
                                        p.index = i;
                                        p.confirm(cx);
                                    })
                                })
                                .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(title))
                                .child(if is_keys(&detail) {
                                    crate::workspace::kbd(&t, detail).into_any_element()
                                } else {
                                    div().flex_none().max_w(px(220.)).truncate().text_size(px(12.)).text_color(t.text3).child(detail).into_any_element()
                                }))
                        })
                        .collect()
                })
                .track_scroll(&self.scroll)
                .h(px(((count.min(12) as f32) * 36. + 12.).min(rows_max)))
                .py(px(6.)),
            )
            .child(
                div()
                    .h(px(36.))
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .border_t_1()
                    .border_color(t.divider)
                    .text_size(px(11.5))
                    .text_color(t.text4)
                    .child(div().flex().items_center().gap(px(5.)).child(crate::workspace::kbd(&t, "↑↓")).child("move"))
                    .child(div().flex().items_center().gap(px(5.)).child(crate::workspace::kbd(&t, "↵")).child("open"))
                    .child(div().flex_1())
                    .children(shortcuts.map(|k| div().flex().items_center().gap(px(5.)).child(crate::workspace::kbd(&t, k)).child("all shortcuts"))),
            )
    }
}

/// Whether an entry's detail is a key hint (drawn as a key chip) rather than words.
fn is_keys(detail: &str) -> bool {
    !detail.is_empty() && detail.chars().count() <= 6 && detail.chars().any(|c| matches!(c, '⌘' | '⌃' | '⌥' | '⇧' | '↵'))
}
