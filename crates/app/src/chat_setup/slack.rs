//! Setup panel for Slack. See `birdsong_chats::slack` for the connector.
//!
//! The user makes a small Slack app in their own workspace from Birdsong's
//! manifest, installs it, and pastes its User OAuth Token (`xoxp-…`). An
//! app-level token (`xapp-…`) is optional and turns on live updates through
//! Socket Mode. Each workspace is one account: run the panel again to add
//! another.

use birdsong_chats::slack;
use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::runtime::Handle;

use crate::zoom::px;

use super::ChatSetupEvent;
use crate::accounts::{Kind, button, field, note, status_banner, step_row, wide};
use crate::setup::Status;
use crate::theme::Theme;

pub struct SlackSetup {
    rt: Handle,
    user_token: Entity<InputState>,
    app_token: Entity<InputState>,
    status: Option<Status>,
    connecting: bool,
    copied: bool,
    /// Bumped on each attempt so a stale answer is ignored.
    job: u64,
}

impl EventEmitter<ChatSetupEvent> for SlackSetup {}

impl SlackSetup {
    pub fn new(rt: Handle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let user_token = cx.new(|cx| InputState::new(window, cx).placeholder("xoxp-…").masked(true));
        let app_token = cx.new(|cx| InputState::new(window, cx).placeholder("xapp-… (optional)").masked(true));
        Self { rt, user_token, app_token, status: None, connecting: false, copied: false, job: 0 }
    }

    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    fn copy_manifest(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(slack::MANIFEST.to_string()));
        self.copied = true;
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let user = Self::value(&self.user_token, cx);
        let app = Self::value(&self.app_token, cx);
        if user.is_empty() || self.connecting {
            return;
        }
        self.connecting = true;
        self.job += 1;
        let job = self.job;
        self.status = Some(Status::Working("Checking the token with Slack…".into()));
        let fut = async move {
            let app = Some(app).filter(|a| !a.is_empty());
            let ws = slack::verify(&user, app.as_deref()).await?;
            let config = slack::account_config(&ws);
            slack::save_tokens(&config.id, &user, app.as_deref())?;
            anyhow::Ok((config, ws.status_line()))
        };
        let rt = self.rt.clone();
        let task = cx.background_executor().spawn(async move { rt.spawn(fut).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.job != job {
                    return;
                }
                this.connecting = false;
                match result {
                    Ok(Ok((config, message))) => {
                        this.status = Some(Status::Success(message.clone()));
                        cx.emit(ChatSetupEvent::Connected(Box::new(config), message));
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
}

impl Render for SlackSetup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let ready = !Self::value(&self.user_token, cx).is_empty() && !self.connecting;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Birdsong reads Slack through a small app that you create in your own workspace. It acts as you: it sees only the conversations you are in, and it sends only what you approve.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(step_row(&t, 1, "Copy the app manifest below."))
                    .child(step_row(&t, 2, "Open the Slack app page. Choose Create New App → From a manifest, and pick your workspace."))
                    .child(step_row(&t, 3, "Paste the manifest, replacing the example. Click Next, then Create."))
                    .child(step_row(&t, 4, "Open Install App and click Install to Workspace. Allow the access."))
                    .child(step_row(&t, 5, "Copy the User OAuth Token (it starts with xoxp-) and paste it below."))
                    .child(step_row(
                        &t,
                        6,
                        "Optional, for live updates: open Basic Information → App-Level Tokens. Generate a token with the connections:write scope and paste it (xapp-) in the second field.",
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(button(
                        &t,
                        "slack-copy-manifest",
                        if self.copied { "Manifest copied ✓" } else { "Copy manifest" },
                        Kind::Ghost,
                        false,
                        cx.listener(|this, _, _, cx| this.copy_manifest(cx)),
                    ))
                    .child(button(&t, "slack-open-apps", "Open the Slack app page ↗", Kind::Link, false, |_, _, cx| {
                        cx.open_url(slack::CREATE_APP_URL)
                    })),
            )
            .child(field(&t, "User OAuth Token", &self.user_token, true))
            .child(field(&t, "App-level token (optional)", &self.app_token, true))
            .child(wide(button(
                &t,
                "slack-connect",
                if self.connecting { "Checking…" } else { "Connect Slack" },
                Kind::Primary,
                !ready,
                cx.listener(|this, _, w, cx| this.connect(w, cx)),
            )))
            .child(note(
                &t,
                "One workspace per account: repeat these steps to add another workspace. Without an app-level token, Birdsong checks for new messages every 30 seconds, and new replies in older threads may not show. Add the app-level token to get them.",
            ))
            .children(self.status.as_ref().map(|s| status_banner(&t, s)))
    }
}
