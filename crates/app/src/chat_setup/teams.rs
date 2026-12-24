//! Setup panel for Microsoft Teams. See `birdsong_chats::teams` for the connector.
//!
//! Teams reuses the Microsoft app registration saved for Outlook. With one
//! saved, the panel is a single sign-in button; without one, it shows the
//! registration steps, including the Graph permissions Teams needs.

use birdsong_chats::teams::auth;
use birdsong_mail::AppCredentials;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::runtime::Handle;

#[allow(unused_imports)]
use crate::zoom::px;

use super::ChatSetupEvent;
use crate::accounts::{Kind, button, field, note, status_banner, step_row, wide};
use crate::setup::{Status, system_opener};
use crate::theme::Theme;

const REGISTRATIONS_URL: &str = "https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade";

pub const WORK_ONLY: &str = "Teams works only with work or school Microsoft 365 accounts. Personal Microsoft accounts (Outlook.com, Hotmail, Live) cannot read Teams chats through Microsoft Graph.";

pub const STEPS: [&str; 6] = [
    "Open App registrations in Microsoft Entra and choose New registration.",
    "Name it Birdsong and pick Accounts in any organizational directory and personal Microsoft accounts.",
    "Under Redirect URI choose Public client/native and enter http://localhost.",
    "In API permissions choose Add a permission → Microsoft Graph → Delegated permissions, and tick Chat.ReadWrite, User.Read, offline_access, openid and email.",
    "If your organization does not let users consent to apps, ask an admin to choose Grant admin consent on that page.",
    "Copy the Application (client) ID from the overview page.",
];

pub fn permissions_hint() -> String {
    format!(
        "Birdsong uses your saved Microsoft app registration. If you set it up for Outlook only, add these Microsoft Graph delegated permissions to it first: {}.",
        auth::PERMISSIONS.join(", ")
    )
}

pub fn registered(apps: &AppCredentials) -> bool {
    apps.microsoft_client_id.as_deref().is_some_and(|s| !s.trim().is_empty())
}

pub struct TeamsSetup {
    rt: Handle,
    apps: AppCredentials,
    editing: bool,
    client_id: Entity<InputState>,
    connecting: bool,
    status: Option<Status>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ChatSetupEvent> for TeamsSetup {}

impl TeamsSetup {
    pub fn new(rt: Handle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let apps = AppCredentials::load(&AppCredentials::default_path());
        let value = apps.microsoft_client_id.clone().unwrap_or_default();
        let client_id = cx.new(|cx| InputState::new(window, cx).placeholder("Application (client) ID").default_value(value));
        let sub = cx.subscribe_in(&client_id, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { .. } => this.save(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        Self { rt, editing: !registered(&apps), apps, client_id, connecting: false, status: None, _subs: vec![sub] }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let id = self.client_id.read(cx).value().to_string();
        if id.trim().is_empty() {
            return;
        }
        let mut apps = self.apps.clone();
        apps.set_microsoft(&id);
        match apps.save(&AppCredentials::default_path()) {
            Ok(()) => {
                self.apps = apps;
                self.editing = false;
                self.status = None;
            }
            Err(e) => self.status = Some(Status::Failure(format!("Could not save the app registration: {e:#}"))),
        }
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        self.connecting = true;
        self.status = Some(Status::Working("Waiting for Microsoft in your browser…".into()));
        let apps = self.apps.clone();
        let rt = self.rt.clone();
        let fut = async move {
            let secrets = birdsong_mail::credentials::core_secrets();
            auth::connect(&apps, &system_opener(), &secrets).await
        };
        let task = cx.background_executor().spawn(async move { rt.spawn(fut).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.connecting = false;
                match result {
                    Ok(Ok(signed_in)) => {
                        this.status = Some(Status::Success(signed_in.message.clone()));
                        cx.emit(ChatSetupEvent::Connected(Box::new(signed_in.config), signed_in.message));
                    }
                    Ok(Err(e)) => this.status = Some(Status::Failure(format!("{e:#}"))),
                    Err(e) => this.status = Some(Status::Failure(format!("Setup stopped unexpectedly: {e}"))),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_registration(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let ready = !self.client_id.read(cx).value().trim().is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child("One-time setup"))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Microsoft only signs in registered apps. Register a free one for yourself (about two minutes). Outlook and Teams accounts share it.",
            ))
            .child(div().flex().flex_col().gap(px(8.)).children(STEPS.iter().enumerate().map(|(i, s)| step_row(t, i + 1, *s))))
            .child(
                button(t, "teams-entra", "Open App registrations ↗", Kind::Link, false, |_, _, cx| cx.open_url(REGISTRATIONS_URL))
                    .text_size(px(12.5)),
            )
            .child(field(t, "", &self.client_id, false))
            .child(wide(button(t, "teams-save", "Save", Kind::Primary, !ready, cx.listener(|this, _, _, cx| this.save(cx)))))
    }

    fn render_sign_in(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(wide(button(
                t,
                "teams-signin",
                if self.connecting { "Waiting for Microsoft…" } else { "Sign in with Microsoft ↗" },
                Kind::Primary,
                self.connecting,
                cx.listener(|this, _, w, cx| this.connect(w, cx)),
            )))
            .child(div().text_size(px(12.)).text_color(t.text3).child(permissions_hint()))
            .child(
                button(t, "teams-change", "Change app registration", Kind::Link, false, cx.listener(|this, _, _, cx| {
                    this.editing = true;
                    this.status = None;
                    cx.notify();
                }))
                .text_size(px(12.))
                .text_color(t.text3),
            )
    }
}

impl Render for TeamsSetup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let body = if self.editing { self.render_registration(&t, cx) } else { self.render_sign_in(&t, cx) };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(note(&t, WORK_ONLY))
            .child(body)
            .children(self.status.as_ref().map(|s| status_banner(&t, s)))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{AppCredentials, STEPS, WORK_ONLY, permissions_hint, registered};

    #[test]
    fn panel_needs_a_registration_and_names_the_graph_permissions() {
        let mut apps = AppCredentials::default();
        assert!(!registered(&apps));
        apps.set_microsoft("   ");
        assert!(!registered(&apps));
        apps.set_microsoft("client-1");
        assert!(registered(&apps));
        assert!(permissions_hint().contains("Chat.ReadWrite"));
        assert!(STEPS.iter().any(|s| s.contains("Chat.ReadWrite") && s.contains("Microsoft Graph")));
        assert!(WORK_ONLY.contains("work or school"));
    }
}
