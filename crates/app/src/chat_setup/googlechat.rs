//! Setup panel for Google Chat. See `birdsong_chats::googlechat` for the connector.
//!
//! Google Chat reuses the Google OAuth client that Gmail setup saves. When that
//! client exists, the panel shows the extra Chat API steps and one sign-in
//! button; otherwise it first asks for the client, as Gmail setup does.

use birdsong_chats::googlechat::setup::{self as chat, CONSENT_SCOPES};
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

const CONSOLE_LIBRARY: &str = "https://console.cloud.google.com/apis/library/chat.googleapis.com";
const CONSOLE_CHAT_CONFIG: &str = "https://console.cloud.google.com/apis/api/chat.googleapis.com/hangouts-chat";
const CONSOLE_DATA_ACCESS: &str = "https://console.cloud.google.com/auth/scopes";
const CONSOLE_CREDENTIALS: &str = "https://console.cloud.google.com/apis/credentials";

/// The steps a Google client needs before Google Chat sign-in works.
pub fn chat_steps() -> Vec<String> {
    vec![
        "Use a Google Workspace (work or school) account. Personal @gmail.com accounts cannot use the Google Chat API.".into(),
        "In the Cloud project of your Google client, open APIs & Services → Library and enable Google Chat API.".into(),
        "Open Google Chat API → Configuration. Enter an app name (for example Birdsong), an avatar URL (any HTTPS PNG or JPEG) and a description. Leave Interactive features off and press Save. Google needs this before Birdsong can send.".into(),
        format!("Open Google Auth Platform → Data access → Add or remove scopes. Add {}, then save.", CONSENT_SCOPES.join(", ")),
        "Under Audience, add your Workspace account as a test user. If the project belongs to your Workspace organization, choose Internal instead; then there is no 7-day sign-in expiry.".into(),
    ]
}

/// The steps to create the Google client itself, when none is saved yet.
pub fn client_steps() -> [&'static str; 4] {
    [
        "In Google Cloud console, create or pick a project.",
        "Google Auth Platform → Branding: enter an app name and your email address.",
        "Credentials → Create credentials → OAuth client ID → Desktop app.",
        "Copy the client ID and secret below. Gmail sign-in uses the same client.",
    ]
}

pub struct GoogleChatSetup {
    rt: Handle,
    apps: AppCredentials,
    editing_client: bool,
    client_id: Entity<InputState>,
    client_secret: Entity<InputState>,
    connecting: bool,
    status: Option<Status>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ChatSetupEvent> for GoogleChatSetup {}

impl GoogleChatSetup {
    pub fn new(rt: Handle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let apps = AppCredentials::load(&AppCredentials::default_path());
        let id = apps.google_client_id.clone().unwrap_or_default();
        let secret = apps.google_client_secret.clone().unwrap_or_default();
        let client_id = cx.new(|cx| InputState::new(window, cx).placeholder("…apps.googleusercontent.com").default_value(id));
        let client_secret = cx.new(|cx| InputState::new(window, cx).masked(true).default_value(secret));
        let subs = [&client_id, &client_secret]
            .into_iter()
            .map(|i| {
                cx.subscribe_in(i, window, |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => this.save_client(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                })
            })
            .collect();
        Self {
            rt,
            editing_client: !apps.google_configured(),
            apps,
            client_id,
            client_secret,
            connecting: false,
            status: None,
            _subs: subs,
        }
    }

    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn save_client(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let (id, secret) = (Self::value(&self.client_id, cx), Self::value(&self.client_secret, cx));
        let mut apps = self.apps.clone();
        match apps.set_google(&id, &secret).and_then(|_| apps.save(&AppCredentials::default_path())) {
            Ok(()) => {
                self.apps = apps;
                self.editing_client = false;
                self.status = Some(Status::Success("Google client saved. Finish the Chat API steps, then sign in.".into()));
            }
            Err(e) => self.status = Some(Status::Failure(format!("{e:#}"))),
        }
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        if !self.apps.google_configured() {
            self.editing_client = true;
            cx.notify();
            return;
        }
        self.connecting = true;
        self.status = Some(Status::Working("Waiting for Google in your browser…".into()));
        let apps = self.apps.clone();
        let rt = self.rt.clone();
        let task = cx.background_executor().spawn(async move {
            rt.spawn(async move {
                let secrets = birdsong_mail::credentials::core_secrets();
                chat::connect(&apps, &system_opener(), &secrets).await
            })
            .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.connecting = false;
                match result {
                    Ok(Ok(c)) => {
                        this.status = None;
                        cx.emit(ChatSetupEvent::Connected(Box::new(c.config), c.message));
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

    fn link(t: &Theme, id: &'static str, label: &'static str, url: &'static str) -> Stateful<Div> {
        button(t, id, format!("{label} ↗"), Kind::Link, false, move |_, _, cx| cx.open_url(url)).text_size(px(12.5))
    }

    fn steps_box(t: &Theme, steps: &[String]) -> Div {
        div()
            .p(px(10.))
            .rounded(px(8.))
            .bg(t.hover)
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(steps.iter().enumerate().map(|(i, s)| step_row(t, i + 1, s.clone())))
    }

    fn render_client(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let ready = !Self::value(&self.client_id, cx).trim().is_empty() && !Self::value(&self.client_secret, cx).trim().is_empty();
        let steps: Vec<String> = client_steps().iter().map(|s| s.to_string()).collect();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child("One-time setup: Google client"))
            .child(div().text_size(px(12.5)).text_color(t.text2).child(
                "Google only issues tokens to a registered app. Create a free Desktop client once. Gmail and Google Chat both use it.",
            ))
            .child(Self::steps_box(t, &steps))
            .child(Self::link(t, "gc-console", "Open Google Cloud Console", CONSOLE_CREDENTIALS))
            .child(field(t, "Client ID", &self.client_id, false))
            .child(field(t, "Client secret", &self.client_secret, true))
            .child(div().flex().child(button(
                t,
                "gc-save",
                "Save and continue",
                Kind::Primary,
                !ready,
                cx.listener(|this, _, w, cx| this.save_client(w, cx)),
            )))
    }

    fn render_signin(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child("One-time setup: Google Chat API"))
            .child(div().text_size(px(12.5)).text_color(t.text2).child(
                "Your Google client is saved. Google Chat needs a few more settings in the same Cloud project.",
            ))
            .child(Self::steps_box(t, &chat_steps()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(Self::link(t, "gc-enable", "Enable the API", CONSOLE_LIBRARY))
                    .child(Self::link(t, "gc-config", "Chat app configuration", CONSOLE_CHAT_CONFIG))
                    .child(Self::link(t, "gc-scopes", "Data access", CONSOLE_DATA_ACCESS)),
            )
            .child(wide(button(
                t,
                "gc-signin",
                if self.connecting { "Waiting for Google…" } else { "Sign in with Google ↗" },
                Kind::Primary,
                self.connecting,
                cx.listener(|this, _, w, cx| this.connect(w, cx)),
            )))
            .child(note(t, "Birdsong reads your spaces, group chats and direct messages, and sends only what you write."))
            .child(
                button(t, "gc-change", "Change Google client", Kind::Link, false, cx.listener(|this, _, _, cx| {
                    this.editing_client = true;
                    this.status = None;
                    cx.notify();
                }))
                .text_size(px(12.5))
                .text_color(t.text3),
            )
    }
}

impl Render for GoogleChatSetup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let body = if self.editing_client { self.render_client(&t, cx) } else { self.render_signin(&t, cx) };
        div().flex().flex_col().gap(px(14.)).child(body).children(self.status.as_ref().map(|s| status_banner(&t, s)))
    }
}

#[cfg(test)]
mod tests {
    use super::{CONSENT_SCOPES, chat_steps, client_steps};

    #[test]
    fn steps_name_every_scope_and_the_workspace_rule() {
        let steps = chat_steps().join("\n");
        for s in CONSENT_SCOPES {
            assert!(steps.contains(s), "{s}");
        }
        assert!(steps.contains("Google Workspace"));
        assert!(steps.contains("@gmail.com"));
        assert!(steps.contains("Configuration"));
        assert!(client_steps().iter().any(|s| s.contains("Desktop app")));
    }
}
