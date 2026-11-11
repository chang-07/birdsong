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
        Variant::Destructive => (gpui_kit::white(), t.destructive, t.destructive.opacity(0.9)),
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
