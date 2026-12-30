use std::path::PathBuf;

use birdsong_core::{AccountConfig, ConfigKind};
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::accounts::{AccountsUi, Kind, button, step_row, wide};
use crate::setup::Choice;
use crate::theme::{Theme, hex};

const EMAIL: [Choice; 6] = [Choice::AppleMail, Choice::Gmail, Choice::Outlook, Choice::Icloud, Choice::Fastmail, Choice::OtherEmail];
const CHATS: [Choice; 7] = [Choice::Imessage, Choice::WhatsApp, Choice::Telegram, Choice::Slack, Choice::Teams, Choice::GoogleChat, Choice::Beeper];

const PANEL_WIDTH: f32 = 620.;

/// The buttons at the bottom of a page: back (or skip), then on.
type Footer = (Stateful<Div>, Stateful<Div>);

pub const WELCOME: usize = 0;
pub const ACCESS: usize = 1;
pub const CONNECT: usize = 2;
pub const FINISH: usize = 3;

#[derive(Clone)]
pub struct Onboarding {
    pub step: usize,
    pub claude_ready: bool,
    pub calendar_granted: bool,
    pub disk_access: bool,
}

/// Same lookup the assistant uses, so "ready" here means the assistant can actually run.
pub fn claude_path() -> Option<PathBuf> {
    crate::assistant::claude_path()
}

pub fn is_connected(choice: Choice, accounts: &[AccountConfig]) -> bool {
    let host = |pred: &dyn Fn(&str) -> bool| accounts.iter().any(|a| a.imap.as_ref().is_some_and(|i| pred(&i.host)));
    match choice {
        Choice::Beeper => accounts.iter().any(|a| a.kind == ConfigKind::Beeper),
        Choice::Imessage => accounts.iter().any(|a| a.kind == ConfigKind::Imessage),
        Choice::AppleMail => accounts.iter().any(|a| a.kind == ConfigKind::Applemail),
        Choice::Matrix => accounts.iter().any(|a| a.kind == ConfigKind::Matrix),
        Choice::Gmail => host(&|h| h == "imap.gmail.com"),
        Choice::Outlook => host(&|h| h == "outlook.office365.com"),
        Choice::Icloud => host(&|h| h.contains("mail.me.com")),
        Choice::Fastmail => host(&|h| h == "imap.fastmail.com"),
        Choice::WhatsApp => accounts.iter().any(|a| a.kind == ConfigKind::Whatsapp),
        Choice::Telegram => accounts.iter().any(|a| a.kind == ConfigKind::Telegram),
        Choice::Slack => accounts.iter().any(|a| a.kind == ConfigKind::Slack),
        Choice::Teams => accounts.iter().any(|a| a.kind == ConfigKind::Teams),
        Choice::GoogleChat => accounts.iter().any(|a| a.kind == ConfigKind::Googlechat),
        Choice::OtherEmail => false,
    }
}

impl Onboarding {
    pub fn new(step: usize) -> Self {
        let mut o = Self { step: step.min(FINISH), claude_ready: false, calendar_granted: false, disk_access: false };
        o.refresh();
        o
    }

    pub fn refresh(&mut self) {
        self.claude_ready = claude_path().is_some();
        self.disk_access = birdsong_local::disk_access::granted();
        self.calendar_granted =
            self.calendar_granted || birdsong_local::calendar::access() == birdsong_local::CalendarAccess::Granted;
    }

    pub fn render(&self, t: &Theme, accounts: &[AccountConfig], _: &mut Window, cx: &mut Context<AccountsUi>) -> AnyElement {
        let (body, footer) = match self.step {
            WELCOME => (self.welcome(t, cx).into_any_element(), None),
            ACCESS => (self.access(t, accounts).into_any_element(), Some(self.access_footer(t, cx))),
            CONNECT => (self.connect(t, accounts, cx).into_any_element(), Some(self.connect_footer(t, accounts.is_empty(), cx))),
            _ => (self.finish(t, cx).into_any_element(), Some(self.finish_footer(t, cx))),
        };
        div()
            .id("onboarding")
            .absolute()
            .inset_0()
            .occlude()
            .bg(t.page)
            .flex()
            .flex_col()
            .child(div().h(px(28.)).flex_none().window_control_area(WindowControlArea::Drag))
            .child(
                div().id("onboarding-scroll").flex_1().min_h_0().overflow_y_scroll().child(
                    div().w_full().min_h_full().px(px(16.)).py(px(16.)).flex().flex_col().items_center().justify_center().child(body),
                ),
            )
            // Below the scroll area, so the buttons show however long the page is.
            .children(footer.map(|(back, next)| {
                div().flex_none().w_full().px(px(16.)).pt(px(14.)).flex().justify_center().child(
                    div().w_full().max_w(px(PANEL_WIDTH)).flex().items_center().child(back).child(div().flex_1()).child(div().w(px(180.)).child(wide(next))),
                )
            }))
            .child(self.dots(t))
            .into_any_element()
    }

    fn step_button(t: &Theme, id: &'static str, label: &'static str, kind: Kind, step: usize, cx: &mut Context<AccountsUi>) -> Stateful<Div> {
        button(t, id, label, kind, false, cx.listener(move |this, _, _, cx| this.set_step(step, cx)))
    }

    fn welcome(&self, t: &Theme, cx: &mut Context<AccountsUi>) -> impl IntoElement + use<> {
        div()
            .max_w_full()
            .p(px(40.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(14.))
            .child(
                div()
                    .size(px(56.))
                    .rounded(px(15.))
                    .bg(t.text)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(svg().path("icons/feather.svg").size(px(28.)).text_color(t.page)),
            )
            .child(div().text_size(px(34.)).font_weight(FontWeight::SEMIBOLD).child("Welcome to Birdsong"))
            .child(
                div()
                    .w_full()
                    .max_w(px(520.))
                    .text_size(px(15.))
                    .text_color(t.text2)
                    .text_center()
                    .child("Your chats and mail in one calm inbox, with an assistant that drafts replies.")
                    .child("Nothing ever sends until you approve it."),
            )
            .child(div().pt(px(10.)).w(px(220.)).child(wide(button(t, "ob-start", "Get started", Kind::Primary, false, cx.listener(
                |this, _, _, cx| this.set_step(ACCESS, cx),
            )))))
    }

    /// Full Disk Access, as a guided step. The page checks every second (see
    /// `AccountsUi::watch_disk_access`), so it turns green on its own once the
    /// switch in System Settings is on.
    fn access(&self, t: &Theme, accounts: &[AccountConfig]) -> impl IntoElement + use<> {
        let on = self.disk_access;
        let connected = birdsong_local::disk_access::affected(accounts);
        Self::panel(t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("Let Birdsong read Messages, Mail and WhatsApp"))
                    .child(div().text_size(px(13.5)).text_color(t.text2).child(
                        "iMessage, Apple Mail and WhatsApp for Mac keep their data in protected folders. macOS lets Birdsong read them only with Full Disk Access. Birdsong reads them on this Mac and uploads nothing.",
                    )),
            )
            .child(
                div()
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(t.hover)
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(step_row(t, 1, "Click Open Settings below."))
                    .child(step_row(t, 2, "Turn on the switch next to Birdsong. If Birdsong is not in the list, click +, then choose Birdsong in Applications."))
                    .child(step_row(t, 3, "If macOS asks to quit and reopen Birdsong, click Quit & Reopen. This page then shows a check mark.")),
            )
            .child(check_row(
                t,
                on,
                if on { "Full Disk Access is on" } else { "Waiting for Full Disk Access…" },
                match (on, connected.is_empty()) {
                    (true, false) => format!("Connected: {}. You can remove an account at any time.", connected.join(", ")),
                    (true, true) => "Birdsong can read iMessage, Apple Mail and WhatsApp. It tells you if access stops.".into(),
                    (false, _) => "This page checks by itself, then connects these apps for you.".into(),
                },
                None,
            ))
    }

    fn access_footer(&self, t: &Theme, cx: &mut Context<AccountsUi>) -> Footer {
        if self.disk_access {
            return (
                Self::step_button(t, "ob-access-back", "Back", Kind::Ghost, WELCOME, cx),
                Self::step_button(t, "ob-access-next", "Continue", Kind::Primary, CONNECT, cx),
            );
        }
        (
            Self::step_button(t, "ob-access-skip", "Skip: I don't use these apps", Kind::Ghost, CONNECT, cx),
            button(t, "ob-access-open", "Open Settings", Kind::Primary, false, |_, _, cx| cx.open_url(birdsong_local::disk_access::SETTINGS_URL)),
        )
    }

    fn panel(t: &Theme) -> Div {
        div()
            .w_full()
            .max_w(px(PANEL_WIDTH))
            .p(px(28.))
            .rounded(px(18.))
            .bg(t.raised)
            .border_1()
            .border_color(t.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(18.))
    }

    fn connect(&self, t: &Theme, accounts: &[AccountConfig], cx: &mut Context<AccountsUi>) -> impl IntoElement + use<> {
        Self::panel(t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("Connect your inboxes"))
                    .child(div().text_size(px(13.5)).text_color(t.text2).child(
                        "Add as many as you like now, or more later from Settings (⌘,) › Accounts. Passwords and tokens stay on this Mac.",
                    )),
            )
            .when(!accounts.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.text3).child("Connected"))
                        .children(accounts.iter().map(|a| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(div().flex_none().text_color(t.live).font_weight(FontWeight::BOLD).child("✓"))
                                .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(a.label.clone()))
                                .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.text3).when(a.kind == ConfigKind::Imap, |d| d.child(a.address.clone())))
                                .child(AccountsUi::space_toggle(t, a, cx))
                        })),
                )
            })
            .child(section(t, "Email", &EMAIL, accounts, cx))
            .child(section(t, "Chats", &CHATS, accounts, cx))
    }

    fn connect_footer(&self, t: &Theme, none: bool, cx: &mut Context<AccountsUi>) -> Footer {
        (
            Self::step_button(t, "ob-connect-back", "Back", Kind::Ghost, ACCESS, cx),
            Self::step_button(t, "ob-continue", if none { "Skip for now" } else { "Continue" }, if none { Kind::Ghost } else { Kind::Primary }, FINISH, cx),
        )
    }

    fn finish(&self, t: &Theme, cx: &mut Context<AccountsUi>) -> impl IntoElement + use<> {
        let claude = if self.claude_ready {
            (
                "Claude Code is installed",
                "Birdsong uses it, with your sign-in, to summarize and draft replies. When you use it, the text of the messages it reads is sent to Anthropic. Automatic drafting is off until you turn it on; Birdsong's check-in texts also use it.",
            )
        } else {
            (
                "Install Claude Code for the assistant",
                "Run this command in Terminal, then run claude once to sign in. The assistant sends the text of messages it reads to Anthropic. Everything else works without it.",
            )
        };
        let granted = self.calendar_granted;
        // Once access is denied, macOS does not ask again: only System Settings can turn it on.
        let denied = !granted && birdsong_local::calendar::access() == birdsong_local::CalendarAccess::Denied;
        let calendar_action = if granted {
            None
        } else if denied {
            Some(button(t, "ob-cal", "Open System Settings", Kind::Ghost, false, |_, _, cx| cx.open_url(crate::calendar::SETTINGS_URL)).into_any_element())
        } else {
            Some(button(t, "ob-cal", "Allow", Kind::Ghost, false, cx.listener(|this, _, _, cx| this.request_calendar(cx))).into_any_element())
        };
        let calendar_detail = if denied {
            "Optional. Shows your week next to your messages, read-only. Access is off: turn on Birdsong in System Settings › Privacy & Security › Calendars."
        } else {
            "Optional. Shows your week next to your messages, read-only."
        };
        Self::panel(t)
            .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("Almost there"))
            .child(check_row(t, self.claude_ready, claude.0, claude.1, None))
            .when(!self.claude_ready, |d| d.child(command_row(t, INSTALL_CLAUDE)))
            .child(check_row(t, granted, "Calendar", calendar_detail, calendar_action))
            .child(check_row(
                t,
                true,
                "You approve every send",
                "The assistant can only queue drafts. They wait in Drafts to approve until you send them.",
                None,
            ))
    }

    fn finish_footer(&self, t: &Theme, cx: &mut Context<AccountsUi>) -> Footer {
        (
            Self::step_button(t, "ob-back", "Back", Kind::Ghost, CONNECT, cx),
            button(t, "ob-open", "Open Birdsong", Kind::Primary, false, cx.listener(|this, _, w, cx| this.finish_onboarding(w, cx))),
        )
    }

    /// The step dots. They must not shrink: a tall page would squeeze the row (and
    /// each dot) to nothing, and the dots would run into each other and the page.
    fn dots(&self, t: &Theme) -> impl IntoElement {
        div()
            .id("ob-dots")
            .flex_none()
            .pt(px(18.))
            .pb(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .role(Role::ProgressIndicator)
            .aria_label(format!("Step {} of {}", self.step + 1, FINISH + 1))
            .children((0..=FINISH).map(|i| {
                let on = i == self.step;
                div().flex_none().h(px(6.)).w(px(if on { 18. } else { 6. })).rounded_full().bg(if on { t.text } else { t.border })
            }))
    }
}

fn section(t: &Theme, title: &'static str, choices: &[Choice], accounts: &[AccountConfig], cx: &mut Context<AccountsUi>) -> impl IntoElement + use<> {
    let tiles: Vec<AnyElement> = choices.iter().map(|c| tile(t, *c, is_connected(*c, accounts), cx).into_any_element()).collect();
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.text3).child(title))
        .child(div().grid().grid_cols(2).gap(px(8.)).children(tiles))
}

fn tile(t: &Theme, choice: Choice, connected: bool, cx: &mut Context<AccountsUi>) -> impl IntoElement + use<> {
    let label = if connected { format!("{}, connected", choice.title()) } else { format!("Connect {}", choice.title()) };
    crate::components::with_a11y(div().id(SharedString::from(format!("tile-{}", choice.key()))), t, label)
        .w_full()
        .min_w_0()
        .p(px(10.))
        .rounded(px(11.))
        .bg(t.field)
        .border_1()
        .border_color(t.border)
        .hover(|s| s.bg(t.selected).border_color(t.text4))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(11.))
        .on_click(cx.listener(move |this, _, w, cx| this.open_setup(Some(choice), w, cx)))
        .child(
            div()
                .size(px(30.))
                .flex_none()
                .rounded(px(8.))
                .bg(hex(choice.color_hex()))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.))
                .font_weight(FontWeight::BOLD)
                .text_color(gpui_kit::white())
                .child(choice.glyph()),
        )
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
                        .items_center()
                        .gap(px(6.))
                        .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).child(choice.title()))
                        .when(choice.is_beta(), |d| d.child(crate::accounts::beta_badge(t))),
                )
                .child(div().text_size(px(11.5)).text_color(t.text3).truncate().child(choice.subtitle())),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if connected { t.live } else { t.text3 })
                .child(if connected { "✓" } else { "+" }),
        )
}

/// The Claude Code install command, shown as code with a Copy button.
const INSTALL_CLAUDE: &str = "curl -fsSL https://claude.ai/install.sh | bash";

fn command_row(t: &Theme, command: &'static str) -> impl IntoElement {
    div()
        .ml(px(30.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .bg(t.field)
                .border_1()
                .border_color(t.border)
                .font_family("Menlo")
                .text_size(px(12.))
                .text_color(t.text)
                .child(command),
        )
        .child(button(t, "ob-copy-cmd", "Copy", Kind::Ghost, false, move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(command.to_string()))))
}

fn check_row(t: &Theme, ok: bool, title: &'static str, detail: impl Into<SharedString>, trailing: Option<AnyElement>) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .gap(px(12.))
        .child(
            div()
                .size(px(18.))
                .flex_none()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .when(ok, |d| d.bg(t.live).text_color(gpui_kit::white()).child("✓"))
                .when(!ok, |d| d.border_1().border_color(t.text3)),
        )
        .child(
            div()
                .flex_1()
                // Without this the text keeps its one-line width and leaves the page.
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(title))
                .child(div().text_size(px(12.5)).text_color(t.text2).child(detail.into())),
        )
        .children(trailing)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{Choice, ConfigKind, Onboarding, is_connected};
    use birdsong_core::ServerConfig;

    #[test]
    fn connected_choices_follow_config() {
        let mut gmail = crate::setup::local_config("g", ConfigKind::Imap, "Gmail", "a@gmail.com");
        gmail.imap = Some(ServerConfig { host: "imap.gmail.com".into(), port: Some(993), user: "a".into(), password: None });
        let beeper = crate::setup::beeper_config();
        let accounts = vec![gmail, beeper];
        assert!(is_connected(Choice::Gmail, &accounts));
        assert!(is_connected(Choice::Beeper, &accounts));
        assert!(!is_connected(Choice::Outlook, &accounts));
        assert!(!is_connected(Choice::Imessage, &accounts));
        assert!(!is_connected(Choice::OtherEmail, &accounts));
    }

    #[test]
    fn step_is_clamped() {
        assert_eq!(Onboarding::new(9).step, super::FINISH);
    }
}
