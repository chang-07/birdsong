#![allow(dead_code)]

use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::theme::Theme;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    Primary,
    Secondary,
    Outline,
    Ghost,
    Destructive,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Sm,
    Md,
    Icon,
    IconSm,
}

pub fn button(t: &Theme, id: impl Into<ElementId>, label: impl Into<SharedString>, variant: Variant, size: Size) -> Stateful<Div> {
    let (h, pad, w) = match size {
        Size::Sm => (30., 12., None),
        Size::Md => (34., 16., None),
        Size::Icon => (30., 0., Some(30.)),
        Size::IconSm => (26., 0., Some(26.)),
    };
    let (fg, bg, hover) = match variant {
        Variant::Primary => (t.primary_fg, t.primary, t.primary.opacity(0.9)),
        Variant::Secondary => (t.text, t.muted, t.selected),
        Variant::Outline => (t.text, t.page, t.hover),
        Variant::Ghost => (t.text2, gpui_kit::transparent_black(), t.hover),
        Variant::Destructive => (if t.dark { t.page } else { gpui_kit::white() }, t.destructive, t.destructive.opacity(0.9)),
    };
    div()
        .id(id)
        .h(px(h))
        .when_some(w, |d, w| d.w(px(w)).justify_center())
        .px(px(pad))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(6.))
        .bg(bg)
        .when(variant == Variant::Outline, |d| d.border_1().border_color(t.border))
        .hover(move |s| s.bg(hover))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .cursor_pointer()
        .child(label.into())
}

pub fn card(t: &Theme) -> Div {
    div().rounded(px(12.)).bg(t.raised).border_1().border_color(t.divider).shadow_sm().p(px(18.))
}

pub fn badge(t: &Theme, text: impl Into<SharedString>, dot: Option<Hsla>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(t.muted)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text)
        .when_some(dot, |d, c| d.child(div().size(px(6.)).rounded_full().bg(c)))
        .child(text.into())
}

pub fn separator(t: &Theme) -> Div {
    div().h(px(1.)).w_full().flex_none().bg(t.divider)
}

/// One look for every conversation: chats with people and with the assistant use
/// the same text size, bubble shape and composer.
pub mod chat {
    use gpui_kit::prelude::*;
    use gpui_kit::*;

    use crate::theme::Theme;
    use crate::zoom::px;

    pub const TEXT: f32 = 13.5;
    pub const LINE: f32 = 19.5;
    pub const RADIUS: f32 = 16.;
    /// The corner of the last bubble in a run, on the sender's side.
    pub const TAIL: f32 = 6.;
    pub const COMPOSER_RADIUS: f32 = 20.;
    pub const SEND: f32 = 30.;

    /// A message bubble. `out` is your own message; `tail` marks the last one of a run.
    pub fn bubble(t: &Theme, out: bool, tail: bool) -> Div {
        div()
            .px(px(12.))
            .py(px(7.))
            .rounded(px(RADIUS))
            .when(tail && out, |d| d.rounded_br(px(TAIL)))
            .when(tail && !out, |d| d.rounded_bl(px(TAIL)))
            .bg(if out { t.bubble_out } else { t.bubble_in })
            .text_color(if out { t.bubble_out_text } else { t.text })
            .text_size(px(TEXT))
            .line_height(px(LINE))
    }

    /// The box around a message field.
    pub fn composer(t: &Theme) -> Div {
        div().rounded(px(COMPOSER_RADIUS)).bg(t.field).border_1().border_color(t.border).flex().items_end().gap(px(4.))
    }

    /// The round send button. `active` when there is text to send.
    pub fn send_button(t: &Theme, id: impl Into<ElementId>, active: bool) -> Stateful<Div> {
        div()
            .id(id)
            .size(px(SEND))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .text_size(px(15.))
            .font_weight(FontWeight::BOLD)
            .bg(if active { t.primary } else { t.text.opacity(0.08) })
            .text_color(if active { t.primary_fg } else { t.text3 })
            .when(active, |d| d.cursor_pointer())
            .child("↑")
    }
}
