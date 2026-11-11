use birdsong_core::FeedFilter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::*;
use gpui_kit::prelude::*;

use crate::model::{Model, Tab};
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

#[derive(Clone, Debug)]
pub enum Command {
    Open(String),
    Tab(Tab),
    Filter(FeedFilter),
    Approvals,
    ToggleSidebar,
    Archive,
    ToggleRead,
    Mute,
    Calendar,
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
    input: Entity<InputState>,
    entries: Vec<Entry>,
    index: usize,
    scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

const ACTIONS: &[(&str, &str)] = &[
    ("Go to Inbox", "⌘2"),
    ("Go to Chats", ""),
    ("Go to Mail", ""),
    ("Show unread", "⌘3"),
    ("Show archive", "⌘4"),
    ("Drafts to approve", "⇧⌘E"),
    ("Archive conversation", "⌘E"),
    ("Mark read / unread", "⇧⌘U"),
    ("Mute conversation", "⇧⌘M"),
    ("Show / hide sidebar", "⌃⌘S"),
    ("Go to Calendar", "⌘5"),
];

fn action_command(i: usize) -> Command {
    match i {
        0 => Command::Tab(Tab::Inbox),
        1 => Command::Tab(Tab::Chats),
        2 => Command::Tab(Tab::Mail),
        3 => Command::Filter(FeedFilter::Unread),
        4 => Command::Filter(FeedFilter::Archived),
        5 => Command::Approvals,
        6 => Command::Archive,
        7 => Command::ToggleRead,
        8 => Command::Mute,
        10 => Command::Calendar,
        _ => Command::ToggleSidebar,
    }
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
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Jump to a conversation or run a command"));
        input.update(cx, |s, cx| s.focus(window, cx));
        let subs = vec![cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.refilter(cx);
            }
        })];
        let mut p = Self { model, input, entries: vec![], index: 0, scroll: UniformListScrollHandle::new(), _subs: subs };
        p.refilter(cx);
        p
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let q = self.input.read(cx).value().trim().to_lowercase();
        let m = self.model.read(cx);
        let mut scored: Vec<(i64, Entry)> = ACTIONS
            .iter()
            .enumerate()
            .filter_map(|(i, (title, key))| {
                fuzzy(&q, title).map(|s| (s + 50, Entry { title: (*title).into(), detail: (*key).into(), command: action_command(i) }))
            })
            .collect();
        for item in m.items.iter().take(400) {
            let info = SourceInfo::of_item(item);
            if let Some(s) = fuzzy(&q, &info.title) {
                scored.push((s, Entry { title: info.title, detail: info.name, command: Command::Open(item.conversation.id.clone()) }));
            }
        }
        if q.is_empty() {
            scored.sort_by_key(|(_, e)| !matches!(e.command, Command::Open(_)));
        } else {
            scored.sort_by_key(|e| std::cmp::Reverse(e.0));
        }
        scored.truncate(60);
        self.entries = scored.into_iter().map(|(_, e)| e).collect();
        self.index = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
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

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let rows: Vec<(String, String, bool)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.title.clone(), e.detail.clone(), i == self.index))
            .collect();
        let count = rows.len();
        let entity = cx.entity();
        div()
            .key_context("Palette")
            .on_action(cx.listener(|this, _: &Up, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.confirm(cx)))
            .on_action(cx.listener(|_, _: &Close, _, cx| cx.emit(PaletteEvent::Dismiss)))
            .w(px(560.))
            .rounded(px(14.))
            .bg(t.raised)
            .border_1()
            .border_color(t.border)
            .shadow_2xl()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(div().p(px(10.)).border_b_1().border_color(t.divider).child(Input::new(&self.input).appearance(false)))
            .child(
                uniform_list("palette-rows", count, move |range, _, _| {
                    range
                        .filter_map(|i| rows.get(i).map(|r| (i, r.clone())))
                        .map(|(i, (title, detail, on))| {
                            let entity = entity.clone();
                            div().w_full().px(px(6.)).child(div()
                                .id(i)
                                .w_full()
                                .h(px(34.))
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .rounded(px(7.))
                                .when(on, |d| d.bg(t.selected))
                                .when(!on, |d| d.hover(|s| s.bg(t.hover)))
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, |p, cx| {
                                        p.index = i;
                                        p.confirm(cx);
                                    })
                                })
                                .child(div().flex_1().truncate().text_size(px(13.5)).child(title))
                                .child(div().text_size(px(11.5)).text_color(t.text3).child(detail)))
                        })
                        .collect()
                })
                .track_scroll(&self.scroll)
                .h(px((count.min(10) as f32) * 34. + 12.))
                .py(px(6.)),
            )
    }
}
