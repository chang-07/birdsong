//! The Settings sheet (⌘,): every preference in one place, in sections.

use gpui_kit::prelude::*;
use gpui_kit::*;
use gpui_kit::base::FocusTrapElement as _;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::appearance::{Accent, Appearance, DarkTheme, LightTheme, Mode};
use crate::model::Model;
use crate::theme::Theme;
use birdsong_core::ConnectorState;

actions!(settings_sheet, [OpenSettings, CloseSettings]);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    General,
    Appearance,
    Assistant,
    Privacy,
    Accounts,
    IPhone,
    Shortcuts,
    About,
}

impl Section {
    pub const ALL: [Section; 8] = [
        Section::General,
        Section::Appearance,
        Section::Assistant,
        Section::Privacy,
        Section::Accounts,
        Section::IPhone,
        Section::Shortcuts,
        Section::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Appearance => "Appearance",
            Section::Assistant => "Assistant",
            Section::Privacy => "Privacy",
            Section::Accounts => "Accounts",
            Section::IPhone => "iPhone",
            Section::Shortcuts => "Shortcuts",
            Section::About => "About",
        }
    }
}

/// The open sheet. The workspace observes it to take focus back when the sheet closes.
#[derive(Default)]
pub(crate) struct Slot(Option<Entity<SettingsSheet>>);

impl Global for Slot {}

pub struct SettingsSheet {
    focus: FocusHandle,
    model: Entity<Model>,
    section: Section,
    disk_access: Option<bool>,
    scroll: ScrollHandle,
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloseSettings, Some("SettingsSheet"))]);
}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<Slot>().is_some_and(|s| s.0.is_some())
}

pub fn open(model: Entity<Model>, section: Section, cx: &mut App) {
    // The keyboard shortcuts sheet draws under Settings; only one sheet shows at a time.
    if crate::shortcuts::is_open(cx) {
        crate::shortcuts::close(cx);
    }
    let sheet = cx.new(|cx| SettingsSheet { focus: cx.focus_handle(), model, section, disk_access: None, scroll: ScrollHandle::new() });
    let focus = sheet.read(cx).focus.clone();
    let weak = sheet.downgrade();
    cx.set_global(Slot(Some(sheet)));
    // Full Disk Access is checked by reading protected files; do it off the main thread.
    let task = cx.background_executor().spawn(async { birdsong_local::disk_access::granted() });
    cx.spawn(async move |cx| {
        let granted = task.await;
        let _ = weak.update(cx, |s, cx| {
            s.disk_access = Some(granted);
            cx.notify();
        });
    })
    .detach();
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
            .id("settings-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .bg(t.scrim)
            .flex()
            .items_center()
            .justify_center()
            .on_click(|_, _, cx| close(cx))
            .child(div().id("settings-wrap").on_click(|_, _, cx| cx.stop_propagation()).child(sheet))
            .into_any_element(),
    )
}

// ---------- small controls ----------

/// `label` is the setting's title, which VoiceOver reads with the on or off state.
fn switch(t: &Theme, id: impl Into<ElementId>, label: &'static str, on: bool) -> Stateful<Div> {
    let el = div()
        .id(id)
        .flex_none()
        .w(px(36.))
        .h(px(20.))
        .rounded_full()
        .p(px(2.))
        .flex()
        .when(on, |d| d.justify_end().bg(t.accent))
        .when(!on, |d| d.justify_start().bg(t.muted).border_1().border_color(t.border))
        .cursor_pointer()
        .child(div().size(px(16.)).rounded_full().bg(if on { t.primary_fg } else { t.text3 }).shadow_sm());
    crate::components::focusable(el, t)
        .role(Role::Switch)
        .aria_label(label)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
}

fn small_button(t: &Theme, id: impl Into<ElementId>, label: impl Into<SharedString>, primary: bool) -> Stateful<Div> {
    let label = label.into();
    let el = div()
        .id(id)
        .flex_none()
        .h(px(28.))
        .px(px(12.))
        .flex()
        .items_center()
        .rounded(px(7.))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .when(primary, |d| d.bg(t.primary).text_color(t.primary_fg))
        .when(!primary, |d| d.border_1().border_color(t.border).text_color(t.text).hover(|s| s.bg(t.hover)))
        .cursor_pointer()
        .child(label.clone());
    crate::components::with_a11y(el, t, label)
}

/// One setting: a title and a line of help on the left, the control on the right.
fn row(t: &Theme, title: &'static str, help: Option<&'static str>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .py(px(12.))
        .border_b_1()
        .border_color(t.divider)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(div().text_size(px(13.5)).text_color(t.text).child(title))
                .children(help.map(|h| div().text_size(px(12.)).line_height(relative(1.4)).text_color(t.text3).child(h))),
        )
        .child(control)
}

fn group_title(t: &Theme, text: &'static str) -> Div {
    div().pt(px(18.)).pb(px(6.)).text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text3).child(text.to_uppercase())
}

/// A small picture of a theme: its page, its sidebar, two lines of text and your bubble.
fn theme_tile(theme: &Theme, label: &'static str, selected: bool, ring: Hsla, id: impl Into<ElementId>) -> Stateful<Div> {
    let line = |w: f32, c: Hsla| div().h(px(4.)).w(px(w)).rounded_full().bg(c);
    let el = div()
        .id(id)
        .rounded(px(9.))
        .cursor_pointer()
        .child(
            div()
                .w(px(104.))
                .h(px(66.))
                .rounded(px(9.))
                .overflow_hidden()
                .border_2()
                .border_color(if selected { ring } else { theme.border })
                .bg(theme.page)
                .flex()
                .child(div().w(px(26.)).h_full().bg(theme.sidebar).border_r_1().border_color(theme.divider))
                .child(
                    div()
                        .flex_1()
                        .p(px(8.))
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(line(44., theme.text))
                        .child(line(30., theme.text3))
                        .child(div().flex().justify_end().mt(px(4.)).child(div().h(px(10.)).w(px(32.)).rounded(px(5.)).bg(theme.bubble_out))),
                ),
        );
    crate::components::with_a11y(el, theme, label).aria_selected(selected)
}

impl SettingsSheet {
    fn set_section(&mut self, s: Section, cx: &mut Context<Self>) {
        self.section = s;
        self.scroll = ScrollHandle::new();
        cx.notify();
    }

    fn choose(&mut self, f: impl FnOnce(&mut Appearance), cx: &mut Context<Self>) {
        let mut a = Appearance::get(cx);
        f(&mut a);
        crate::appearance::choose(a, cx);
        cx.notify();
    }

    fn render_general(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let login = crate::background::open_at_login();
        let zoom = crate::zoom::factor();
        vec![
            group_title(t, "Startup").into_any_element(),
            row(
                t,
                "Open at login",
                Some("Start Birdsong in the background when you log in, so new messages keep arriving."),
                switch(t, "s-login", "Open at login", login).on_click(cx.listener(move |this, _, _, cx| {
                    if let Err(e) = crate::background::set_open_at_login(!login) {
                        tracing::warn!("open at login: {e}");
                        let msg = format!("Couldn't change open at login: {e}");
                        this.model.update(cx, |_, cx| cx.emit(crate::model::ModelEvent::Toast(msg)));
                    }
                    cx.notify();
                })),
            )
            .into_any_element(),
            group_title(t, "Text").into_any_element(),
            row(
                t,
                "Text size",
                Some("Also ⌘+ and ⌘−."),
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(small_button(t, "s-zoom-out", "−", false).aria_label("Zoom out").on_click(cx.listener(|_, _, _, cx| {
                        crate::zoom::choose(crate::zoom::next(crate::zoom::factor(), false), cx);
                        cx.notify();
                    })))
                    .child(div().w(px(52.)).text_center().text_size(px(13.)).text_color(t.text).child(format!("{}%", (zoom * 100.).round())))
                    .child(small_button(t, "s-zoom-in", "+", false).aria_label("Zoom in").on_click(cx.listener(|_, _, _, cx| {
                        crate::zoom::choose(crate::zoom::next(crate::zoom::factor(), true), cx);
                        cx.notify();
                    })))
                    .child(small_button(t, "s-zoom-reset", "Reset", false).aria_label("Actual size").on_click(cx.listener(|_, _, _, cx| {
                        crate::zoom::choose(1.0, cx);
                        cx.notify();
                    }))),
            )
            .into_any_element(),
            group_title(t, "Help").into_any_element(),
            row(
                t,
                "Welcome tour",
                Some("Walk through access and account setup again."),
                small_button(t, "s-welcome", "Show again", false).on_click(|_, window, cx| {
                    close(cx);
                    window.dispatch_action(Box::new(crate::accounts::ShowOnboarding), cx);
                }),
            )
            .into_any_element(),
        ]
    }

    fn render_appearance(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let a = Appearance::get(cx);
        let modes = div().flex().p(px(2.)).gap(px(2.)).rounded(px(8.)).bg(t.muted).children(Mode::ALL.into_iter().enumerate().map(|(i, m)| {
            let on = a.mode == m;
            let el = div()
                .id(("s-mode", i))
                .px(px(14.))
                .h(px(26.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .when(on, |d| d.bg(t.page).text_color(t.text).shadow_sm())
                .when(!on, |d| d.text_color(t.text2).hover(|s| s.text_color(t.text)))
                .cursor_pointer()
                .child(m.label());
            crate::components::with_a11y(el, t, m.label())
                .aria_selected(on)
                .on_click(cx.listener(move |this, _, _, cx| this.choose(|a| a.mode = m, cx)))
        }));
        let ring = t.accent;
        let label = |text: &'static str, on: bool| div().text_size(px(12.)).text_color(if on { t.text } else { t.text3 }).child(text);
        let dark_tiles = div().flex().flex_wrap().gap(px(14.)).children(DarkTheme::ALL.into_iter().enumerate().map(|(i, d)| {
            let theme = crate::appearance::with_accent(crate::appearance::dark(d), a.accent);
            let on = a.dark == d;
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(theme_tile(&theme, d.label(), on, ring, ("s-dark", i)).on_click(cx.listener(move |this, _, _, cx| this.choose(|a| a.dark = d, cx))))
                .child(label(d.label(), on))
        }));
        let light_tiles = div().flex().flex_wrap().gap(px(14.)).children(LightTheme::ALL.into_iter().enumerate().map(|(i, l)| {
            let theme = crate::appearance::with_accent(crate::appearance::light(l), a.accent);
            let on = a.light == l;
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(theme_tile(&theme, l.label(), on, ring, ("s-light", i)).on_click(cx.listener(move |this, _, _, cx| this.choose(|a| a.light = l, cx))))
                .child(label(l.label(), on))
        }));
        let accents = div().flex().gap(px(10.)).children(Accent::ALL.into_iter().enumerate().map(|(i, ac)| {
            let color = ac.color(t.dark).unwrap_or(if t.dark { gpui_kit::rgb(0xF5F5F5).into() } else { gpui_kit::rgb(0x0A0A0A).into() });
            let on = a.accent == ac;
            let el = div()
                .id(("s-accent", i))
                .size(px(30.))
                .rounded_full()
                .p(px(3.))
                .border_2()
                .border_color(if on { color } else { gpui_kit::transparent_black() })
                .cursor_pointer()
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(ac.label()).build(window, cx))
                .child(div().size_full().rounded_full().bg(color));
            crate::components::with_a11y(el, t, ac.label())
                .aria_selected(on)
                .on_click(cx.listener(move |this, _, _, cx| this.choose(|a| a.accent = ac, cx)))
        }));
        let backdrops = div().flex().flex_wrap().gap(px(14.)).children(crate::appearance::Backdrop::ALL.into_iter().enumerate().map(|(i, b)| {
            let on = a.backdrop == b;
            let sky = std::rc::Rc::new(std::cell::RefCell::new(crate::moonrise::Sky::new()));
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    crate::components::with_a11y(div()
                        .id(("s-backdrop", i))
                        .w(px(128.))
                        .h(px(80.))
                        .rounded(px(10.))
                        .overflow_hidden()
                        .relative()
                        .bg(t.page)
                        .border_2()
                        .border_color(if on { ring } else { t.border })
                        .cursor_pointer()
                        .child(crate::moonrise::background(sky, 14., 0., *t, b)), t, b.label())
                        .aria_selected(on)
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(|a| a.backdrop = b, cx))),
                )
                .child(label(b.label(), on))
        }));
        vec![
            group_title(t, "Mode").into_any_element(),
            row(t, "Appearance", Some("System follows macOS and switches with it."), modes).into_any_element(),
            group_title(t, "Dark theme").into_any_element(),
            div().py(px(10.)).child(dark_tiles).into_any_element(),
            group_title(t, "Light theme").into_any_element(),
            div().py(px(10.)).child(light_tiles).into_any_element(),
            group_title(t, "Accent").into_any_element(),
            row(t, "Accent color", Some("Used for unread marks, focus, the assistant and your own messages."), accents).into_any_element(),            group_title(t, "Background").into_any_element(),
            div().pt(px(4.)).text_size(px(12.)).text_color(t.text3).child("Shown on the home screen. Chats and the assistant use a quieter version.").into_any_element(),
            div().py(px(10.)).child(backdrops).into_any_element(),
        ]
    }

    fn render_assistant(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let auto = crate::agent::enabled(cx);
        let store = self.model.read(cx).store.clone();
        let checkins = crate::companion::checkins_enabled(&store);
        vec![
            group_title(t, "Drafts").into_any_element(),
            row(
                t,
                "Draft replies automatically",
                Some("When a message arrives, Claude Code writes a reply for you to approve. The message text is sent to Anthropic."),
                switch(t, "s-auto", "Draft replies automatically", auto).on_click(cx.listener(move |_, _, _, cx| {
                    crate::agent::set_enabled(!auto, cx);
                    cx.notify();
                })),
            )
            .into_any_element(),
            row(
                t,
                "Drafts to approve",
                Some("Nothing is sent until you approve it here. Also ⇧⌘E."),
                small_button(t, "s-drafts", "Open", false).on_click(|_, window, cx| {
                    close(cx);
                    window.dispatch_action(Box::new(crate::workspace::OpenApprovals), cx);
                }),
            )
            .into_any_element(),
            group_title(t, "Check-ins").into_any_element(),
            row(
                t,
                "Birdsong check-ins",
                Some("A morning brief and nudges in the Birdsong chat, between 8:00 and 23:00."),
                switch(t, "s-checkins", "Birdsong check-ins", checkins).on_click(cx.listener(move |_, _, _, cx| {
                    crate::companion::set_checkins(&store, !checkins);
                    cx.notify();
                })),
            )
            .into_any_element(),
        ]
    }

    fn render_privacy(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let previews = crate::embeds::enabled();
        let (status, color) = match self.disk_access {
            None => ("Checking…", t.text3),
            Some(true) => ("On", t.live),
            Some(false) => ("Off", t.destructive),
        };
        vec![
            group_title(t, "Your data").into_any_element(),
            div()
                .py(px(12.))
                .text_size(px(12.5))
                .line_height(relative(1.5))
                .text_color(t.text2)
                .child("Birdsong has no server for your accounts. Your messages are stored on this Mac and go straight between it and each service.")
                .into_any_element(),
            div()
                .pb(px(12.))
                .text_size(px(12.5))
                .line_height(relative(1.5))
                .text_color(t.text2)
                .child("If you turn on iPhone sync with On-server sync, the Birdsong relay forwards data between this Mac and your iPhone. The data is end-to-end encrypted, and the relay cannot read it. The relay can see device IDs, data sizes and times.")
                .into_any_element(),
            div()
                .pb(px(12.))
                .text_size(px(12.5))
                .line_height(relative(1.5))
                .text_color(t.text2)
                .child("Peer-to-peer connects the devices directly. To find each other and to get through routers, they use public relays and a DNS discovery service run by n0, the company that makes iroh. These services see device keys, IP addresses, data sizes and times, but not your data. Turn on \"Use only direct connections\" in Settings ▸ iPhone to keep away from them.")
                .into_any_element(),
            group_title(t, "Access").into_any_element(),
            row(
                t,
                "Full Disk Access",
                Some("Needed to read iMessage, WhatsApp and Apple Mail on this Mac."),
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().flex().items_center().gap(px(6.)).text_size(px(12.5)).text_color(color).child(div().size(px(7.)).rounded_full().bg(color)).child(status))
                    .child(small_button(t, "s-fda", "Open System Settings", false).on_click(|_, _, cx| cx.open_url(birdsong_local::disk_access::SETTINGS_URL))),
            )
            .into_any_element(),
            group_title(t, "Links").into_any_element(),
            row(
                t,
                "Link previews",
                Some("Fetch a preview for links you receive. The link's site sees your IP address."),
                switch(t, "s-previews", "Link previews", previews).on_click(cx.listener(move |_, _, _, cx| {
                    crate::embeds::choose(!previews, cx);
                    cx.notify();
                })),
            )
            .into_any_element(),
        ]
    }

    fn render_accounts(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let statuses = self.model.read(cx).statuses.clone();
        let mut out = vec![group_title(t, "Connected").into_any_element()];
        if statuses.is_empty() {
            out.push(div().py(px(12.)).text_size(px(13.)).text_color(t.text3).child("No accounts yet.").into_any_element());
        }
        for (i, s) in statuses.iter().enumerate() {
            let (state, color) = match s.state {
                ConnectorState::Live => ("Connected", t.live),
                ConnectorState::Connecting => ("Connecting…", t.amber),
                ConnectorState::Error => ("Needs attention", t.destructive),
                ConnectorState::Idle => ("Paused", t.text3),
            };
            out.push(
                div()
                    .id(("s-acct", i))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(t.divider)
                    .child(div().size(px(10.)).rounded(px(3.)).bg(crate::theme::hex(&s.account.color_hex)))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.5)).text_color(t.text).child(s.account.label.clone()))
                    .child(div().flex().items_center().gap(px(6.)).text_size(px(12.)).text_color(t.text3).child(div().size(px(6.)).rounded_full().bg(color)).child(state))
                    .into_any_element(),
            );
        }
        out.push(
            div()
                .pt(px(16.))
                .flex()
                .gap(px(8.))
                .child(small_button(t, "s-manage", "Manage accounts…", true).on_click(|_, window, cx| {
                    close(cx);
                    window.dispatch_action(Box::new(crate::accounts::OpenAccounts), cx);
                }))
                .into_any_element(),
        );
        out
    }

    fn render_iphone(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use crate::iphone::{self, Status};
        use birdsong_core::SyncMode;
        let v = iphone::view(cx);
        let on = v.enabled;
        let mut out = vec![
            group_title(t, "iPhone sync").into_any_element(),
            row(
                t,
                "Sync with your iPhone",
                Some("Birdsong on your iPhone gets your recent chats, mail and drafts from this Mac, end-to-end encrypted. Keep this Mac on with Birdsong open."),
                switch(t, "s-iphone", "Sync with your iPhone", on).on_click(cx.listener(move |_, _, _, cx| {
                    iphone::set_enabled(!on, cx);
                    cx.notify();
                })),
            )
            .into_any_element(),
        ];
        if let Some(e) = &v.error {
            out.push(div().pt(px(10.)).text_size(px(12.5)).text_color(t.destructive).child(e.clone()).into_any_element());
        }
        if !on {
            return out;
        }
        let now = birdsong_core::now_millis();
        // Pairing comes first, so the QR code is in view without scrolling.
        out.push(group_title(t, "Pair an iPhone").into_any_element());
        match &v.pairing {
            None => out.push(
                row(
                    t,
                    "Pair an iPhone",
                    Some("Shows a QR code to scan with Birdsong on your iPhone."),
                    small_button(t, "s-pair", "Pair an iPhone", true).on_click(cx.listener(|this, _, _, cx| {
                        iphone::pair(cx);
                        this.scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    })),
                )
                .into_any_element(),
            ),
            Some(p) => {
                let expired = now >= p.expires_at;
                let code: AnyElement = match &p.confirmed {
                    Some(c) => div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(div().text_size(px(13.5)).text_color(t.text).child(format!("Paired with {}.", c.phone)))
                        .child(div().text_size(px(12.)).text_color(t.text3).child("Make sure your iPhone shows this code:"))
                        .child(
                            div()
                                .text_size(px(28.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .id("s-sas")
                                .role(Role::Group)
                                .aria_label(format!("Confirmation code {}", c.code))
                                .child(c.code.clone()),
                        )
                        .child(div().text_size(px(12.)).line_height(relative(1.4)).text_color(t.text3).child("If the codes are not the same, remove this iPhone below and pair again."))
                        .into_any_element(),
                    None => div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(div().text_size(px(13.5)).text_color(t.text).child("Open Birdsong on your iPhone and scan this code."))
                        .child(div().text_size(px(12.)).line_height(relative(1.4)).text_color(t.text3).child("After the scan, both devices show the same 6-digit confirmation code."))
                        .child(div().text_size(px(12.)).text_color(if expired { t.destructive } else { t.text3 }).child(iphone::expiry_label(now, p.expires_at)))
                        .into_any_element(),
                };
                out.push(
                    div()
                        .py(px(12.))
                        .flex()
                        .gap(px(20.))
                        .items_start()
                        .border_b_1()
                        .border_color(t.divider)
                        .child(
                            div()
                                .flex_none()
                                .p(px(8.))
                                .rounded(px(10.))
                                .bg(gpui_kit::white())
                                .border_1()
                                .border_color(t.border)
                                .id("s-qr")
                                .role(Role::Group)
                                .aria_label("Pairing QR code")
                                .child(qr_view(p.qr.clone(), expired || p.confirmed.is_some())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(14.))
                                .child(code)
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(8.))
                                        .when(expired || p.confirmed.is_some(), |d| {
                                            d.child(small_button(t, "s-pair-again", "New code", false).on_click(cx.listener(|_, _, _, cx| {
                                                crate::iphone::pair(cx);
                                                cx.notify();
                                            })))
                                        })
                                        .child(small_button(t, "s-pair-done", if p.confirmed.is_some() { "Done" } else { "Cancel" }, p.confirmed.is_some()).on_click(cx.listener(
                                            |_, _, _, cx| {
                                                crate::iphone::close_pairing(cx);
                                                cx.notify();
                                            },
                                        ))),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }

        let (status, color) = match &v.status {
            Status::Connected => (v.status.label(), t.live),
            Status::Failed(_) => (v.status.label(), t.destructive),
            Status::Off => (v.status.label(), t.text3),
            _ => (v.status.label(), t.amber),
        };
        out.push(group_title(t, "Connection").into_any_element());
        out.push(
            div()
                .py(px(10.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .children(SyncMode::ALL.into_iter().enumerate().map(|(i, m)| {
                    let selected = v.mode == m;
                    let el = div()
                        .id(("s-sync-mode", i))
                        .flex()
                        .items_start()
                        .gap(px(10.))
                        .p(px(12.))
                        .rounded(px(9.))
                        .border_1()
                        .border_color(if selected { t.accent } else { t.border })
                        .when(selected, |d| d.bg(t.selected))
                        .when(!selected, |d| d.hover(|s| s.bg(t.hover)))
                        .cursor_pointer()
                        .child(
                            div()
                                .mt(px(2.))
                                .size(px(14.))
                                .flex_none()
                                .rounded_full()
                                .border_1()
                                .border_color(if selected { t.accent } else { t.text3 })
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(selected, |d| d.child(div().size(px(7.)).rounded_full().bg(t.accent))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(div().text_size(px(13.5)).text_color(t.text).child(iphone::mode_title(m)))
                                .child(div().text_size(px(12.)).line_height(relative(1.4)).text_color(t.text3).child(iphone::mode_help(m))),
                        );
                    crate::components::focusable(el, t)
                        .role(Role::RadioButton)
                        .aria_label(iphone::mode_title(m))
                        .aria_selected(selected)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if !selected {
                                iphone::set_mode(m, cx);
                            }
                            cx.notify();
                        }))
                }))
                .into_any_element(),
        );
        out.push(
            row(
                t,
                "Status",
                None,
                div()
                    .max_w(px(320.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.5))
                    .text_color(color)
                    .child(div().flex_none().size(px(7.)).rounded_full().bg(color))
                    .child(div().min_w_0().child(status)),
            )
            .into_any_element(),
        );
        if v.mode == SyncMode::PeerToPeer || v.direct_only {
            let direct = v.direct_only;
            out.push(
                row(
                    t,
                    "Use only direct connections",
                    Some(iphone::DIRECT_ONLY_HELP),
                    switch(t, "s-direct-only", "Use only direct connections", direct).on_click(cx.listener(move |_, _, _, cx| {
                        iphone::set_direct_only(!direct, cx);
                        cx.notify();
                    })),
                )
                .into_any_element(),
            );
        }

        out.push(group_title(t, "Paired iPhones").into_any_element());
        if v.phones.is_empty() {
            out.push(div().py(px(12.)).text_size(px(13.)).text_color(t.text3).child("No iPhone is paired yet.").into_any_element());
        }
        for (i, p) in v.phones.iter().enumerate() {
            let id = p.id;
            out.push(
                div()
                    .id(("s-phone", i))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(t.divider)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(div().truncate().text_size(px(13.5)).text_color(t.text).child(p.name.clone()))
                            .child(div().text_size(px(12.)).text_color(t.text3).child(iphone::phone_detail(now, p))),
                    )
                    .child(small_button(t, ("s-phone-remove", i), "Remove", false).aria_label(format!("Remove {}", p.name)).on_click(cx.listener(
                        move |_, _, _, cx| {
                            crate::iphone::remove(id, cx);
                            cx.notify();
                        },
                    )))
                    .into_any_element(),
            );
        }
        out.push(
            div()
                .pt(px(10.))
                .text_size(px(12.))
                .line_height(relative(1.4))
                .text_color(t.text3)
                .child("Remove an iPhone to stop it at once. It deletes its copy of your messages the next time it connects.")
                .into_any_element(),
        );
        out
    }

    fn render_shortcuts(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use crate::keymap::{KeyBindings, ShortcutAction as S};
        let keys = cx.try_global::<KeyBindings>();
        let common = [S::Palette, S::ChatSwitcher, S::Search, S::Approvals, S::Archive, S::ToggleRead, S::Settings];
        let mut out = vec![group_title(t, "Common").into_any_element()];
        for a in common {
            let hint = keys.and_then(|k| k.hint(a)).unwrap_or_else(|| "—".into());
            out.push(
                div()
                    .flex()
                    .items_center()
                    .py(px(9.))
                    .border_b_1()
                    .border_color(t.divider)
                    .child(div().flex_1().text_size(px(13.5)).text_color(t.text).child(a.title()))
                    .child(div().px(px(8.)).py(px(2.)).rounded(px(6.)).bg(t.muted).text_size(px(12.5)).text_color(t.text2).child(hint))
                    .into_any_element(),
            );
        }
        out.push(
            div()
                .pt(px(16.))
                .child(small_button(t, "s-keys", "Customize shortcuts…", true).on_click(|_, _, cx| {
                    close(cx);
                    crate::shortcuts::open(cx);
                }))
                .into_any_element(),
        );
        out
    }

    fn render_about(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let version = match crate::update::build_number() {
            Some(build) => format!("{} ({build})", crate::update::current_version()),
            None => crate::update::current_version(),
        };
        let available = crate::update::available(cx);
        let update_help = available.as_ref().map(|r| format!("Birdsong {} is available on GitHub.", r.version.trim_start_matches(['v', 'V'])));
        vec![
            group_title(t, "About").into_any_element(),
            row(t, "Version", None, div().text_size(px(13.)).text_color(t.text2).child(version)).into_any_element(),
            div()
                .flex()
                .items_center()
                .gap(px(16.))
                .py(px(12.))
                .border_b_1()
                .border_color(t.divider)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(div().text_size(px(13.5)).text_color(t.text).child("Updates"))
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(relative(1.4))
                                .text_color(t.text3)
                                .child(update_help.unwrap_or_else(|| "Birdsong checks GitHub for a new release once a day. It never installs anything by itself.".into())),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .children(available.map(|r| small_button(t, "s-download", "Download", true).on_click(move |_, _, cx| cx.open_url(&r.url))))
                        .child(small_button(t, "s-check-updates", "Check for Updates", false).on_click(|_, _, cx| crate::update::check_now(cx))),
                )
                .into_any_element(),
            row(
                t,
                "Logs",
                Some("Warnings and crash reports, in ~/Library/Logs/Birdsong. They never contain message text."),
                small_button(t, "s-logs", "Reveal Logs", false).on_click(|_, _, _| crate::logging::reveal()),
            )
            .into_any_element(),
            row(
                t,
                "Licenses",
                Some("Birdsong is MIT licensed. It is built on open-source crates under their own licenses."),
                small_button(t, "s-licenses", "Licenses", false).on_click(|_, _, _| crate::update::open_licenses()),
            )
            .into_any_element(),
        ]
    }
}

impl Render for SettingsSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let viewport = window.viewport_size();
        let (vw, vh) = (crate::zoom::unscale(viewport.width.to_f64() as f32), crate::zoom::unscale(viewport.height.to_f64() as f32));
        let section = self.section;
        let body = match section {
            Section::General => self.render_general(&t, cx),
            Section::Appearance => self.render_appearance(&t, cx),
            Section::Assistant => self.render_assistant(&t, cx),
            Section::Privacy => self.render_privacy(&t, cx),
            Section::Accounts => self.render_accounts(&t, cx),
            Section::IPhone => self.render_iphone(&t, cx),
            Section::Shortcuts => self.render_shortcuts(&t, cx),
            Section::About => self.render_about(&t, cx),
        };
        // GPUI clips children to a rectangle, so the sidebar fill must round its own
        // outer corners to follow the sheet's.
        let nav = div()
            .w(px(184.))
            .flex_none()
            .h_full()
            .rounded_l(px(13.))
            .bg(t.sidebar)
            .border_r_1()
            .border_color(t.divider)
            .p(px(10.))
            .pt(px(18.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().px(px(10.)).pb(px(12.)).text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Settings"))
            .children(Section::ALL.into_iter().enumerate().map(|(i, s)| {
                let on = s == section;
                let el = div()
                    .id(("s-nav", i))
                    .h(px(32.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(7.))
                    .text_size(px(13.))
                    .when(on, |d| d.bg(t.selected).text_color(t.text).font_weight(FontWeight::MEDIUM))
                    .when(!on, |d| d.text_color(t.text2).hover(|st| st.bg(t.hover).text_color(t.text)))
                    .cursor_pointer()
                    .child(s.label());
                crate::components::with_a11y(el, &t, s.label())
                    .aria_selected(on)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_section(s, cx)))
            }));
        let content = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(52.))
                    .px(px(26.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(t.divider)
                    .child(div().flex_1().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(section.label()))
                    .child(
                        crate::components::with_a11y(div()
                            .id("s-close")
                            .size(px(26.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .text_color(t.text3)
                            .hover(|s| s.bg(t.hover).text_color(t.text))
                            .cursor_pointer()
                            .child("✕"), &t, "Close settings")
                            .on_click(|_, _, cx| close(cx)),
                    ),
            )
            .child(div().id("s-body").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll).px(px(26.)).pb(px(24.)).children(body));
        div()
            .id("settings-sheet")
            .key_context("SettingsSheet")
            .role(Role::Dialog)
            .aria_label("Settings")
            .on_action(cx.listener(|_, _: &CloseSettings, _, cx| close(cx)))
            .w(px(780f32.min(vw - 32.).max(0.)))
            .h(px(560f32.min(vh - 32.).max(0.)))
            .rounded(px(14.))
            .overflow_hidden()
            .bg(t.page)
            .border_1()
            .border_color(t.border)
            .shadow_2xl()
            .flex()
            .child(nav)
            .child(content)
            // Tab and Shift-Tab stay inside the sheet.
            .focus_trap("settings-trap", &self.focus)
    }
}

/// Paints the pairing QR code as black squares, whole pixels per module so the
/// edges stay sharp. It is dimmed once the code is used or expired.
fn qr_view(qr: std::sync::Arc<crate::iphone::QrMatrix>, dim: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let n = qr.size.max(1);
            let side = bounds.size.width.min(bounds.size.height);
            let module = (f32::from(side) / n as f32).floor().max(1.);
            let offset = (f32::from(side) - module * n as f32) / 2.;
            let color = if dim { gpui_kit::black().opacity(0.25) } else { gpui_kit::black() };
            for y in 0..n {
                for x in 0..n {
                    if qr.is_dark(x, y) {
                        let origin = point(bounds.origin.x + gpui_kit::px(offset + module * x as f32), bounds.origin.y + gpui_kit::px(offset + module * y as f32));
                        window.paint_quad(fill(Bounds::new(origin, size(gpui_kit::px(module), gpui_kit::px(module))), color));
                    }
                }
            }
        },
    )
    .size(px(184.))
    .flex_none()
}

#[cfg(test)]
mod tests {
    use super::Section;

    #[test]
    fn every_section_has_a_distinct_label() {
        let mut labels: Vec<_> = Section::ALL.iter().map(|s| s.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), Section::ALL.len());
    }
}
