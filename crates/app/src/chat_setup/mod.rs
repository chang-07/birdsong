//! Setup panels for the built-in chat connectors (`birdsong-chats`). Each
//! platform owns one view in its own file, so the platforms can change
//! independently. A panel emits `ChatSetupEvent::Connected` when its account
//! is ready; `Setup` then saves the account and closes.

use birdsong_core::AccountConfig;
use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::runtime::Handle;

use crate::setup::{Choice, Setup};

pub mod googlechat;
pub mod slack;
pub mod teams;
pub mod telegram;

pub enum ChatSetupEvent {
    /// The account is ready: the config to save and a one-line status message.
    #[allow(dead_code)]
    Connected(Box<AccountConfig>, String),
}

#[derive(Clone)]
pub enum Panel {
    Telegram(Entity<telegram::TelegramSetup>),
    Slack(Entity<slack::SlackSetup>),
    Teams(Entity<teams::TeamsSetup>),
    GoogleChat(Entity<googlechat::GoogleChatSetup>),
}

impl Panel {
    pub fn new(choice: Choice, rt: Handle, window: &mut Window, cx: &mut Context<Setup>) -> Option<Self> {
        Some(match choice {
            Choice::Telegram => Self::Telegram(cx.new(|cx| telegram::TelegramSetup::new(rt, window, cx))),
            Choice::Slack => Self::Slack(cx.new(|cx| slack::SlackSetup::new(rt, window, cx))),
            Choice::Teams => Self::Teams(cx.new(|cx| teams::TeamsSetup::new(rt, window, cx))),
            Choice::GoogleChat => Self::GoogleChat(cx.new(|cx| googlechat::GoogleChatSetup::new(rt, window, cx))),
            _ => return None,
        })
    }

    pub fn view(&self) -> AnyView {
        match self {
            Self::Telegram(e) => e.clone().into(),
            Self::Slack(e) => e.clone().into(),
            Self::Teams(e) => e.clone().into(),
            Self::GoogleChat(e) => e.clone().into(),
        }
    }

    pub fn subscribe(
        &self,
        window: &mut Window,
        cx: &mut Context<Setup>,
        f: impl Fn(&mut Setup, &ChatSetupEvent, &mut Context<Setup>) + 'static,
    ) -> Subscription {
        match self {
            Self::Telegram(e) => cx.subscribe_in(e, window, move |this, _, ev, _, cx| f(this, ev, cx)),
            Self::Slack(e) => cx.subscribe_in(e, window, move |this, _, ev, _, cx| f(this, ev, cx)),
            Self::Teams(e) => cx.subscribe_in(e, window, move |this, _, ev, _, cx| f(this, ev, cx)),
            Self::GoogleChat(e) => cx.subscribe_in(e, window, move |this, _, ev, _, cx| f(this, ev, cx)),
        }
    }
}
