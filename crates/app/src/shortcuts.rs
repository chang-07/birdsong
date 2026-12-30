use gpui_kit::prelude::*;
use gpui_kit::*;
use gpui_kit::base::FocusTrapElement as _;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::components::{Size, Variant, button, separator};
use crate::keymap::{self, ALL, GROUPS, KeyBindings, ShortcutAction};
use crate::theme::Theme;

actions!(shortcuts_sheet, [CloseSheet]);

const FIXED: &[(&str, &[(&str, &str)])] = &[
    (
        "Message box",
        &[
            ("↵", "Send"),
            ("⌘↵", "Send"),
            ("⇧↵", "New line"),
            ("/", "Ask Birdsong about this chat"),
        ],
    ),
    (
        "Conversation list",
        &[
            ("J / ↓", "Next conversation"),
            ("K / ↑", "Previous conversation"),
            ("↵ / R", "Reply"),
            ("E", "Archive"),
            ("esc", "Close or clear search"),
        ],
    ),
];

/// The open sheet. The workspace observes it to take focus back when the sheet closes.
#[derive(Default)]
pub(crate) struct Slot(Option<Entity<ShortcutsSheet>>);

impl Global for Slot {}

pub struct ShortcutsSheet {
    focus: FocusHandle,
    recording: Option<ShortcutAction>,
    rejected: Option<String>,
    scroll: ScrollHandle,
    _intercept: Option<Subscription>,
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloseSheet, Some("ShortcutsSheet"))]);
}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<Slot>().is_some_and(|s| s.0.is_some())
}

pub fn toggle(cx: &mut App) {
    if is_open(cx) {
        close(cx);
    } else {
        open(cx);
    }
}

pub fn open(cx: &mut App) {
    // Settings draws over this sheet and takes focus, so close it first.
    if crate::settings::is_open(cx) {
        crate::settings::close(cx);
    }
    let sheet = cx.new(|cx| ShortcutsSheet { focus: cx.focus_handle(), recording: None, rejected: None, scroll: ScrollHandle::new(), _intercept: None });
    let focus = sheet.read(cx).focus.clone();
    cx.set_global(Slot(Some(sheet)));
    cx.defer(move |cx| {
        if let Some(w) = cx.active_window().or_else(|| cx.windows().first().copied()) {
            let _ = w.update(cx, |_, window, cx| window.focus(&focus, cx));
        }
        cx.refresh_windows();
    });
}

pub fn close(cx: &mut App) {
    cx.set_global(Slot(None));
    cx.refresh_windows();
}

pub fn overlay(cx: &App) -> Option<AnyElement> {
    let sheet = cx.try_global::<Slot>()?.0.clone()?;
    let t = Theme::get(cx);
    Some(
        div()
            .id("shortcuts-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .bg(t.scrim)
            .flex()
            .items_center()
            .justify_center()
            .on_click(|_, _, cx| close(cx))
            .child(div().id("shortcuts-wrap").on_click(|_, _, cx| cx.stop_propagation()).child(sheet))
            .into_any_element(),
    )
}

impl ShortcutsSheet {
    fn start_recording(&mut self, action: ShortcutAction, cx: &mut Context<Self>) {
        self.recording = Some(action);
        self.rejected = None;
        let weak = cx.weak_entity();
        self._intercept = Some(cx.intercept_keystrokes(move |ev, _, cx| {
            let stroke = ev.keystroke.clone();
            let _ = weak.update(cx, |sheet, cx| sheet.on_key(&stroke, cx));
            cx.stop_propagation();
        }));
        cx.notify();
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.recording = None;
        self.rejected = None;
        self._intercept = None;
        cx.notify();
    }

    fn on_key(&mut self, stroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(target) = self.recording else { return };
        let m = stroke.modifiers;
        let bare = !(m.platform || m.shift || m.alt || m.control);
        if stroke.key == "escape" {
            self.stop_recording(cx);
            return;
        }
        if stroke.key == "backspace" && bare {
            keymap::update(cx, |k| k.set(None, target));
            self.stop_recording(cx);
            return;
        }
        if let Some(binding) = keymap::Binding::from_keystroke(stroke) {
            if binding.is_reserved() {
                self.rejected = Some(format!("{} is reserved", binding.display()));
                cx.notify();
                return;
            }
            keymap::update(cx, |k| k.set(Some(binding), target));
            self.stop_recording(cx);
        }
    }

    fn row(&self, t: &Theme, keys: &KeyBindings, action: ShortcutAction, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.recording == Some(action);
        let custom = keys.is_custom(action) && !recording;
        let (label, color) = if recording {
            (self.rejected.clone().unwrap_or_else(|| "Type shortcut…".to_string()), if self.rejected.is_some() { t.destructive } else { t.text })
        } else if let Some(h) = keys.hint(action) {
            (h, t.text3)
        } else {
            ("None".to_string(), t.text3)
        };
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).text_color(t.text2).child(action.title()))
            .when(custom, |d| {
                d.child(
                    crate::components::with_a11y(div()
                        .id(SharedString::from(format!("reset-{}", action.raw()))), t, format!("Reset {}", action.title()))
                        .px(px(3.))
                        .text_size(px(11.))
                        .text_color(t.text3)
                        .cursor_pointer()
                        .hover(|s| s.text_color(t.text))
                        .child("↺")
                        .on_click(cx.listener(move |_, _, _, cx| keymap::update(cx, |k| k.reset(action)))),
                )
            })
            .child(
                crate::components::with_a11y(div()
                    .id(SharedString::from(format!("key-{}", action.raw()))), t, format!("{}: {label}. Press to change", action.title()))
                    .min_w(px(44.))
                    .h(px(19.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if recording { t.text3 } else { t.border })
                    .bg(if recording { t.selected } else { t.sidebar })
                    .font_family("Menlo")
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.recording == Some(action) {
                            this.stop_recording(cx);
                        } else {
                            this.start_recording(action, cx);
                        }
                    })),
            )
    }
}

fn section(t: &Theme, title: &'static str, rows: Vec<AnyElement>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.text3).child(title))
        .children(rows)
}

fn key_hint(t: &Theme, text: &'static str) -> impl IntoElement {
    div()
        .px(px(6.))
        .h(px(19.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .border_1()
        .border_color(t.border)
        .bg(t.sidebar)
        .font_family("Menlo")
        .text_size(px(10.5))
        .text_color(t.text3)
        .child(text)
}

impl Render for ShortcutsSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let viewport = window.viewport_size();
        let (vw, vh) = (crate::zoom::unscale(viewport.width.to_f64() as f32), crate::zoom::unscale(viewport.height.to_f64() as f32));
        let keys = cx.global::<KeyBindings>().clone();
        let any_custom = !keys.overrides.is_empty();
        let mut columns: [Vec<AnyElement>; 2] = [vec![], vec![]];
        for (i, g) in GROUPS.iter().enumerate() {
            let rows = ALL.into_iter().filter(|a| a.group() == *g).map(|a| self.row(&t, &keys, a, cx).into_any_element()).collect();
            if let Some(col) = columns.get_mut(usize::from(i >= 3)) {
                col.push(section(&t, g, rows).into_any_element());
            }
        }
        for (title, entries) in FIXED {
            let rows = entries
                .iter()
                .map(|(key, label)| {
                    div()
                        .flex()
                        .items_center()
                        .child(div().flex_1().text_size(px(13.)).text_color(t.text2).child(*label))
                        .child(key_hint(&t, key))
                        .into_any_element()
                })
                .collect();
            columns[1].push(section(&t, title, rows).into_any_element());
        }
        let [left, right] = columns;
        div()
            .id("shortcuts-sheet")
            .key_context("ShortcutsSheet")
            .role(Role::Dialog)
            .aria_label("Keyboard shortcuts")
            .on_action(cx.listener(|this, _: &CloseSheet, _, cx| {
                if this.recording.is_some() {
                    this.stop_recording(cx);
                } else {
                    close(cx);
                }
            }))
            .w(px(680f32.min(vw - 32.).max(0.)))
            .h(px(560f32.min(vh - 32.).max(0.)))
            .rounded(px(14.))
            .bg(t.page)
            .border_1()
            .border_color(t.border)
            .shadow_2xl()
            .flex()
            .flex_col()
            .text_color(t.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(22.))
                    .pt(px(18.))
                    .pb(px(6.))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Keyboard shortcuts"))
                    .child(div().text_size(px(12.)).text_color(t.text3).child("Click a shortcut to change it"))
                    .child(div().flex_1())
                    .when(any_custom, |d| {
                        d.child(button(&t, "shortcuts-reset", "Reset all", Variant::Ghost, Size::Sm).on_click(cx.listener(|this, _, _, cx| {
                            this.stop_recording(cx);
                            keymap::update(cx, |k| k.reset_all());
                        })))
                    })
                    .child(button(&t, "shortcuts-done", "Done", Variant::Outline, Size::Sm).on_click(cx.listener(|this, _, _, cx| {
                        this.stop_recording(cx);
                        close(cx);
                    }))),
            )
            .child(div().px(px(22.)).pt(px(6.)).child(separator(&t)))
            .child(
                div()
                    .id("shortcuts-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .p(px(22.))
                            .flex()
                            .gap(px(28.))
                            .child(div().flex_1().min_w_0().flex().flex_col().gap(px(22.)).children(left))
                            .child(div().flex_1().min_w_0().flex().flex_col().gap(px(22.)).children(right)),
                    ),
            )
            // Tab and Shift-Tab stay inside the sheet.
            .focus_trap("shortcuts-trap", &self.focus)
    }
}
