//! Setup panel for Telegram. See `birdsong_chats::telegram` for the connector.
//!
//! Steps: the app keys from my.telegram.org (once), the phone number, the
//! login code, and the two-step verification password if the account has one.

use std::future::Future;
use std::sync::Arc;

use birdsong_chats::telegram::{AppKeys, Login, SignedIn, Step as LoginStep};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::runtime::Handle;

#[allow(unused_imports)]
use crate::zoom::px;

use super::ChatSetupEvent;
use crate::accounts::{Kind, button, field, note, status_banner, step_row};
use crate::setup::Status;
use crate::theme::Theme;

const APPS_URL: &str = "https://my.telegram.org/apps";

const KEY_STEPS: [&str; 4] = [
    "Open my.telegram.org and sign in with your phone number. Telegram sends the code to your Telegram app.",
    "Open API development tools.",
    "Fill in App title (for example Birdsong) and Short name. Pick Desktop as the platform. Leave the URL empty.",
    "Copy api_id and api_hash below.",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Keys,
    Phone,
    Code,
    Password,
}

struct Inputs {
    api_id: Entity<InputState>,
    api_hash: Entity<InputState>,
    phone: Entity<InputState>,
    code: Entity<InputState>,
    password: Entity<InputState>,
}

pub struct TelegramSetup {
    rt: Handle,
    i: Inputs,
    keys: Option<AppKeys>,
    stage: Stage,
    login: Option<Arc<Login>>,
    /// The number the code went to, as Telegram got it.
    phone: String,
    hint: Option<String>,
    busy: bool,
    job: u64,
    status: Option<Status>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ChatSetupEvent> for TelegramSetup {}

impl TelegramSetup {
    pub fn new(rt: Handle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let keys = AppKeys::load();
        let input = |placeholder: &str, value: String, masked: bool, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(masked).default_value(value))
        };
        let i = Inputs {
            api_id: input("1234567", keys.as_ref().map(|k| k.api_id.to_string()).unwrap_or_default(), false, window, cx),
            api_hash: input("32 letters and digits", keys.as_ref().map(|k| k.api_hash.clone()).unwrap_or_default(), true, window, cx),
            phone: input("+44 7700 900123", String::new(), false, window, cx),
            code: input("12345", String::new(), false, window, cx),
            password: input("Two-step verification password", String::new(), true, window, cx),
        };
        let subs = [&i.api_id, &i.api_hash, &i.phone, &i.code, &i.password]
            .into_iter()
            .map(|e| {
                cx.subscribe_in(e, window, |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                })
            })
            .collect();
        let stage = if keys.is_some() { Stage::Phone } else { Stage::Keys };
        let s = Self { rt, i, keys, stage, login: None, phone: String::new(), hint: None, busy: false, job: 0, status: None, _subs: subs };
        s.focus_stage(window, cx);
        s
    }

    fn value(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn clear(&self, input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) {
        input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
    }

    fn focus_stage(&self, window: &mut Window, cx: &mut Context<Self>) {
        let input = match self.stage {
            Stage::Keys => &self.i.api_id,
            Stage::Phone => &self.i.phone,
            Stage::Code => &self.i.code,
            Stage::Password => &self.i.password,
        };
        input.update(cx, |s, cx| s.focus(window, cx));
    }

    fn go(&mut self, stage: Stage, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = stage;
        self.focus_stage(window, cx);
        cx.notify();
    }

    fn ready(&self, cx: &App) -> bool {
        if self.busy {
            return false;
        }
        let filled = |i: &Entity<InputState>| !self.value(i, cx).trim().is_empty();
        match self.stage {
            Stage::Keys => filled(&self.i.api_id) && filled(&self.i.api_hash),
            Stage::Phone => filled(&self.i.phone),
            Stage::Code => filled(&self.i.code),
            Stage::Password => !self.value(&self.i.password, cx).is_empty(),
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        match self.stage {
            Stage::Keys => self.save_keys(window, cx),
            Stage::Phone => self.send_code(window, cx),
            Stage::Code => self.send_login_code(window, cx),
            Stage::Password => self.send_password(window, cx),
        }
    }

    /// Run `fut` on the Tokio runtime and hand its result to `done` on the UI thread.
    fn run<T: Send + 'static>(
        &mut self,
        working: &str,
        fut: impl Future<Output = T> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.busy = true;
        self.job += 1;
        self.status = Some(Status::Working(working.into()));
        let job = self.job;
        let rt = self.rt.clone();
        let task = cx.background_executor().spawn(async move { rt.spawn(fut).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.job != job {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(v) => done(this, v, window, cx),
                    Err(e) => this.status = Some(Status::Failure(format!("Setup stopped unexpectedly: {e}"))),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parsed = AppKeys::parse(&self.value(&self.i.api_id, cx), &self.value(&self.i.api_hash, cx));
        let saved = parsed.and_then(|k| k.save().map(|()| k).map_err(|e| format!("Could not save the keys: {e:#}")));
        match saved {
            Ok(keys) => {
                self.keys = Some(keys);
                // A new app means a new connection.
                self.login = None;
                self.status = None;
                self.go(Stage::Phone, window, cx);
            }
            Err(e) => {
                self.status = Some(Status::Failure(e));
                cx.notify();
            }
        }
    }

    fn send_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(keys) = self.keys.clone() else { return self.go(Stage::Keys, window, cx) };
        let phone = self.value(&self.i.phone, cx);
        let login = self.login.clone();
        let fut = async move {
            let login = login.unwrap_or_else(|| Login::start(keys));
            let result = login.request_code(&phone).await;
            (login, result)
        };
        self.run("Asking Telegram for a code…", fut, window, cx, |this, (login, result), window, cx| {
            this.login = Some(login);
            match result {
                Ok(phone) => {
                    this.phone = phone;
                    this.status = None;
                    this.clear(&this.i.code.clone(), window, cx);
                    this.go(Stage::Code, window, cx);
                }
                Err(e) => this.status = Some(Status::Failure(e)),
            }
        });
    }

    fn send_login_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = self.login.clone() else { return self.go(Stage::Phone, window, cx) };
        let code = self.value(&self.i.code, cx);
        let fut = async move { login.submit_code(&code).await };
        self.run("Signing in…", fut, window, cx, |this, result, window, cx| match result {
            Ok(LoginStep::Done(signed_in)) => this.finish(*signed_in, cx),
            Ok(LoginStep::Password { hint }) => {
                this.hint = hint;
                this.status = None;
                this.go(Stage::Password, window, cx);
            }
            Err(e) => this.status = Some(Status::Failure(e)),
        });
    }

    fn send_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = self.login.clone() else { return self.go(Stage::Phone, window, cx) };
        let password = self.value(&self.i.password, cx);
        let fut = async move { login.submit_password(&password).await };
        self.run("Checking the password…", fut, window, cx, |this, result, window, cx| match result {
            Ok(signed_in) => {
                this.clear(&this.i.password.clone(), window, cx);
                this.finish(signed_in, cx);
            }
            Err(e) => this.status = Some(Status::Failure(e)),
        });
    }

    fn finish(&mut self, signed_in: SignedIn, cx: &mut Context<Self>) {
        let who = if signed_in.name.trim().is_empty() { self.phone.clone() } else { signed_in.name.clone() };
        let message = format!("Signed in as {who}. Your recent Telegram chats are loading.");
        // `Setup` shows the success banner.
        self.status = None;
        // The connector opens its own connection from the saved session.
        self.login = None;
        cx.emit(ChatSetupEvent::Connected(Box::new(signed_in.config), message));
    }

    fn back_to_phone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.job += 1;
        self.busy = false;
        self.status = None;
        self.go(Stage::Phone, window, cx);
    }
}

impl Render for TelegramSetup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let body = match self.stage {
            Stage::Keys => self.render_keys(&t, cx),
            Stage::Phone => self.render_phone(&t, cx),
            Stage::Code => self.render_code(&t, cx),
            Stage::Password => self.render_password(&t, cx),
        };
        div().flex().flex_col().gap(px(12.)).child(body).children(self.status.as_ref().map(|s| status_banner(&t, s)))
    }
}

impl TelegramSetup {
    fn primary(&self, t: &Theme, id: &'static str, label: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        button(t, id, label, Kind::Primary, !self.ready(cx), cx.listener(|this, _, w, cx| this.submit(w, cx)))
    }

    fn render_keys(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child("One-time setup"))
            .child(div().text_size(px(12.5)).text_color(t.text2).child(
                "Telegram only lets registered apps use its API. Register Birdsong once, for free. Every Telegram account you add afterwards reuses these keys.",
            ))
            .child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(t.hover)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(KEY_STEPS.iter().enumerate().map(|(n, s)| step_row(t, n + 1, *s))),
            )
            .child(button(t, "tg-apps", "Open my.telegram.org ↗", Kind::Link, false, |_, _, cx| cx.open_url(APPS_URL)).text_size(px(12.5)))
            .child(field(t, "api_id", &self.i.api_id, false))
            .child(field(t, "api_hash", &self.i.api_hash, true))
            .child(div().flex().child(self.primary(t, "tg-keys-save", "Save and continue", cx)))
            .into_any_element()
    }

    fn render_phone(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Enter the phone number of your Telegram account, with its country code. Telegram sends a login code to your other Telegram apps.",
            ))
            .child(field(t, "Phone number", &self.i.phone, false))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(self.primary(t, "tg-send-code", if self.busy { "Sending…" } else { "Send code" }, cx))
                    .child(
                        button(t, "tg-edit-keys", "Change app keys", Kind::Link, false, cx.listener(|this, _, w, cx| {
                            this.status = None;
                            this.go(Stage::Keys, w, cx);
                        }))
                        .text_size(px(12.5)),
                    ),
            )
            .into_any_element()
    }

    fn render_code(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(format!(
                "Telegram sent a code to {}. Look in the Telegram app on your phone or computer. If you have no Telegram app open, it comes by text message.",
                self.phone
            )))
            .child(field(t, "Login code", &self.i.code, false))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(self.primary(t, "tg-sign-in", if self.busy { "Signing in…" } else { "Sign in" }, cx))
                    .child(self.different_number(t, cx)),
            )
            .child(note(t, "Never share this code. Telegram staff will never ask for it."))
            .into_any_element()
    }

    fn render_password(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "This account has two-step verification. Enter the password you set in Telegram's Privacy and Security settings.",
            ))
            .child(field(t, "Password", &self.i.password, true))
            .children(self.hint.as_ref().map(|h| div().text_size(px(12.)).text_color(t.text3).child(format!("Hint: {h}"))))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(self.primary(t, "tg-password", if self.busy { "Checking…" } else { "Sign in" }, cx))
                    .child(self.different_number(t, cx)),
            )
            .into_any_element()
    }

    fn different_number(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        button(t, "tg-other-number", "Use a different number", Kind::Link, false, cx.listener(|this, _, w, cx| this.back_to_phone(w, cx)))
            .text_size(px(12.5))
    }
}
