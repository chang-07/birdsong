use birdsong_core::AccountKind;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::components::{Size, Variant, button, separator};
use crate::keymap::{KeyBindings, ShortcutAction};
use crate::model::Model;
use crate::spaces::{Members, Space};
use crate::theme::{Theme, hex};

actions!(spaces_sheet, [CloseSpaces]);

#[derive(Default)]
struct Slot(Option<Entity<SpacesSheet>>);

impl Global for Slot {}

pub struct SpacesSheet {
    model: Entity<Model>,
    focus: FocusHandle,
    editing: String,
    name: Entity<InputState>,
    _subs: Vec<Subscription>,
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloseSpaces, Some("SpacesSheet"))]);
}

fn sheet(cx: &App) -> Option<Entity<SpacesSheet>> {
    cx.try_global::<Slot>().and_then(|s| s.0.clone())
}

pub fn open(model: &Entity<Model>, target: Option<String>, cx: &mut App) {
    let model = model.clone();
    cx.defer(move |cx| show(&model, target, false, cx));
}

pub fn create(model: &Entity<Model>, cx: &mut App) {
    let model = model.clone();
    cx.defer(move |cx| {
        let mut created = None;
        model.update(cx, |m, cx| {
            m.edit_spaces(cx, |s| {
                created = Some(s.add("New workspace", Members::Accounts { ids: vec![] }));
                true
            })
        });
        show(&model, created, true, cx);
    });
}

fn show(model: &Entity<Model>, target: Option<String>, rename: bool, cx: &mut App) {
    let target = target.unwrap_or_else(|| model.read(cx).spaces.active_id().to_string());
    let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
    let model = model.clone();
    let _ = window.update(cx, move |_, window, cx| {
        let sheet = match sheet(cx) {
            Some(open) => open,
            None => {
                let sheet = cx.new(|cx| SpacesSheet::new(model, window, cx));
                cx.set_global(Slot(Some(sheet.clone())));
                sheet
            }
        };
        sheet.update(cx, |s, cx| {
            s.edit(target, window, cx);
            if rename {
                s.name.update(cx, |i, cx| {
                    i.set_value("", window, cx);
                    i.focus(window, cx);
                });
            } else {
                window.focus(&s.focus, cx);
            }
        });
    });
    cx.refresh_windows();
}

pub fn close(cx: &mut App) {
    cx.set_global(Slot(None));
    cx.refresh_windows();
}

pub fn overlay(cx: &App) -> Option<AnyElement> {
    let sheet = sheet(cx)?;
    let t = Theme::get(cx);
    Some(
        div()
            .id("spaces-scrim")
            .absolute()
            .inset_0()
            .bg(t.scrim)
            .flex()
            .items_center()
            .justify_center()
            .on_click(|_, _, cx| close(cx))
            .child(div().id("spaces-wrap").on_click(|_, _, cx| cx.stop_propagation()).child(sheet))
            .into_any_element(),
    )
}

fn hint(cx: &App, index: usize) -> Option<String> {
    let action = ShortcutAction::workspace(index)?;
    cx.try_global::<KeyBindings>().and_then(|k| k.hint(action))
}

impl SpacesSheet {
    fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Workspace name"));
        let subs = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.subscribe(&name, |this, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let (id, text) = (this.editing.clone(), input.read(cx).value().to_string());
                    this.model.update(cx, |m, cx| m.edit_spaces(cx, |s| s.rename(&id, &text)));
                }
            }),
        ];
        let editing = model.read(cx).spaces.active_id().to_string();
        Self { model, focus: cx.focus_handle(), editing, name, _subs: subs }
    }

    fn edit(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.model.read(cx).spaces.get(&id).map(|s| s.name.clone());
        let Some(name) = name else { return };
        self.editing = id;
        self.name.update(cx, |i, cx| i.set_value(name, window, cx));
        cx.notify();
    }

    fn change(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut crate::spaces::Spaces, &str, &[(String, AccountKind)]) -> bool) {
        let id = self.editing.clone();
        self.model.update(cx, |m, cx| {
            let accounts = m.account_kinds();
            m.edit_spaces(cx, |s| f(s, &id, &accounts));
        });
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.editing.clone();
        let next = {
            let spaces = &self.model.read(cx).spaces;
            let at = spaces.position(&id).unwrap_or(0);
            spaces.list().iter().filter(|s| s.id != id).nth(at.saturating_sub(1)).map(|s| s.id.clone())
        };
        self.model.update(cx, |m, cx| m.edit_spaces(cx, |s| s.remove(&id)));
        if let Some(next) = next {
            self.edit(next, window, cx);
        }
    }

    fn render_list(&self, t: &Theme, spaces: &[Space], cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(196.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(t.divider)
            .bg(t.sidebar)
            .child(
                div().id("spaces-list").flex_1().min_h_0().overflow_y_scroll().p(px(8.)).flex().flex_col().gap(px(2.)).children(
                    spaces.iter().enumerate().map(|(i, s)| {
                        let on = s.id == self.editing;
                        let id = s.id.clone();
                        div()
                            .id(SharedString::from(format!("spaces-row-{}", s.id)))
                            .h(px(30.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(6.))
                            .text_size(px(13.))
                            .text_color(if on { t.text } else { t.text2 })
                            .when(on, |d| d.bg(t.selected))
                            .hover(|d| d.bg(t.hover))
                            .cursor_pointer()
                            .child(div().flex_1().min_w_0().truncate().child(s.name.clone()))
                            .children(hint(cx, i).map(|h| div().text_size(px(11.)).text_color(t.text3).font_family("Menlo").child(h)))
                            .on_click(cx.listener(move |this, _, window, cx| this.edit(id.clone(), window, cx)))
                    }),
                ),
            )
            .child(
                div().p(px(8.)).border_t_1().border_color(t.divider).child(
                    button(t, "spaces-new", "+  New workspace", Variant::Ghost, Size::Sm)
                        .w_full()
                        .on_click(cx.listener(|this, _, _, cx| create(&this.model, cx))),
                ),
            )
    }

    fn render_editor(&self, t: &Theme, space: &Space, count: usize, index: usize, cx: &mut Context<Self>) -> Div {
        let accounts: Vec<(String, String, String, AccountKind)> = self
            .model
            .read(cx)
            .statuses
            .iter()
            .map(|s| (s.account.id.clone(), s.account.label.clone(), s.account.color_hex.clone(), s.account.kind))
            .collect();
        let choice = |id: &'static str, label: &'static str, members: Members, on: bool, cx: &mut Context<Self>| {
            option_row(t, id, label, None, Mark::Radio(on)).on_click(cx.listener(move |this, _, _, cx| {
                let members = members.clone();
                this.change(cx, |s, id, _| s.set_members(id, members));
            }))
        };
        let pinned = matches!(space.members, Members::Accounts { .. });
        let needs_you = space.needs_you;
        let body = div()
            .id("spaces-editor")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(18.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(crate::accounts::field(t, "Name", &self.name, false))
            .child(
                section(t, "Shows conversations from")
                    .child(choice("spaces-all", "All accounts", Members::All, space.members == Members::All, cx))
                    .child(choice("spaces-chats", "All chat accounts", Members::Chats, space.members == Members::Chats, cx))
                    .child(choice("spaces-mail", "All mail accounts", Members::Mail, space.members == Members::Mail, cx))
                    .child(option_row(t, "spaces-pick", "Only these accounts", None, Mark::Radio(pinned)).on_click(cx.listener(|this, _, _, cx| {
                        this.change(cx, |s, id, accounts| {
                            let ids = s.get(id).and_then(|sp| sp.members.resolve(accounts)).unwrap_or_else(|| accounts.iter().map(|(a, _)| a.clone()).collect());
                            s.set_members(id, Members::Accounts { ids })
                        });
                    })))
                    .child(div().pl(px(22.)).flex().flex_col().gap(px(2.)).children(accounts.into_iter().map(|(id, label, color, kind)| {
                        let on = space.members.contains(&id, kind);
                        let detail = if kind == AccountKind::Email { "Mail" } else { "Chat" };
                        option_row(t, SharedString::from(format!("spaces-acct-{id}")), label, Some((color, detail)), Mark::Check(on)).on_click(
                            cx.listener(move |this, _, _, cx| {
                                let account = id.clone();
                                this.change(cx, |s, id, accounts| s.toggle_account(id, &account, accounts));
                            }),
                        )
                    }))),
            )
            .child(
                section(t, "Filter").child(
                    option_row(t, "spaces-needs", "Only conversations waiting on you", None, Mark::Check(needs_you))
                        .on_click(cx.listener(move |this, _, _, cx| this.change(cx, |s, id, _| s.set_needs_you(id, !needs_you)))),
                ).child(
                    div()
                        .pl(px(22.))
                        .text_size(px(12.))
                        .text_color(t.text3)
                        .child("Hides chats you replied to or that went quiet two weeks ago, read mail, and muted conversations."),
                ),
            );
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(body)
            .child(
                div()
                    .px(px(18.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(t.divider)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button(t, "spaces-up", "Move up", Variant::Outline, Size::Sm)
                            .when(index == 0, |d| d.opacity(0.4))
                            .on_click(cx.listener(|this, _, _, cx| this.change(cx, |s, id, _| s.move_by(id, -1)))),
                    )
                    .child(
                        button(t, "spaces-down", "Move down", Variant::Outline, Size::Sm)
                            .when(index + 1 >= count, |d| d.opacity(0.4))
                            .on_click(cx.listener(|this, _, _, cx| this.change(cx, |s, id, _| s.move_by(id, 1)))),
                    )
                    .child(div().flex_1())
                    .when(count > 1, |d| {
                        d.child(
                            button(t, "spaces-delete", "Delete", Variant::Ghost, Size::Sm)
                                .text_color(t.destructive)
                                .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
                        )
                    }),
            )
    }
}

enum Mark {
    Radio(bool),
    Check(bool),
}

fn section(t: &Theme, title: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(div().pb(px(4.)).text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.text3).child(title))
}

fn option_row(
    t: &Theme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    account: Option<(String, &'static str)>,
    mark: Mark,
) -> Stateful<Div> {
    let (on, round) = match mark {
        Mark::Radio(on) => (on, true),
        Mark::Check(on) => (on, false),
    };
    let indicator = div()
        .size(px(14.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if on { t.text } else { t.border })
        .map(|d| if round { d.rounded_full() } else { d.rounded(px(4.)) })
        .when(on && !round, |d| d.bg(t.text).child(svg().path("icons/check.svg").size(px(10.)).text_color(t.page)))
        .when(on && round, |d| d.child(div().size(px(6.)).rounded_full().bg(t.text)));
    div()
        .id(id)
        .h(px(28.))
        .px(px(6.))
        .flex()
        .items_center()
        .gap(px(9.))
        .rounded(px(6.))
        .hover(|d| d.bg(t.hover))
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(t.text)
        .child(indicator)
        .when_some(account.as_ref(), |d, (color, _)| d.child(div().size(px(7.)).flex_none().rounded_full().bg(hex(color))))
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .when_some(account, |d, (_, detail)| d.child(div().text_size(px(11.5)).text_color(t.text3).child(detail)))
}

impl Render for SpacesSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let viewport = window.viewport_size();
        let (vw, vh) = (crate::zoom::unscale(viewport.width.to_f64() as f32), crate::zoom::unscale(viewport.height.to_f64() as f32));
        let spaces = self.model.read(cx).spaces.clone();
        let editing = spaces.get(&self.editing).or_else(|| spaces.current()).cloned();
        let index = editing.as_ref().and_then(|s| spaces.position(&s.id)).unwrap_or(0);
        let shortcuts = match (hint(cx, 0), cx.try_global::<KeyBindings>()) {
            (Some(first), Some(k)) => {
                let cycle = [k.hint(ShortcutAction::PreviousWorkspace), k.hint(ShortcutAction::NextWorkspace)].into_iter().flatten().collect::<Vec<_>>();
                format!("{first} jumps to the first workspace · {} cycles", cycle.join(" "))
            }
            _ => String::new(),
        };
        div()
            .id("spaces-sheet")
            .key_context("SpacesSheet")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &CloseSpaces, _, cx| close(cx)))
            .w(px(640f32.min(vw - 32.).max(0.)))
            .h(px(540f32.min(vh - 32.).max(0.)))
            .rounded(px(14.))
            .bg(t.page)
            .border_1()
            .border_color(t.border)
            .shadow_2xl()
            .overflow_hidden()
            .flex()
            .flex_col()
            .text_color(t.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(18.))
                    .py(px(12.))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Workspaces"))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text3).child(shortcuts))
                    .child(button(&t, "spaces-done", "Done", Variant::Outline, Size::Sm).on_click(|_, _, cx| close(cx))),
            )
            .child(separator(&t))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.render_list(&t, spaces.list(), cx))
                    .children(editing.map(|s| self.render_editor(&t, &s, spaces.list().len(), index, cx))),
            )
    }
}
