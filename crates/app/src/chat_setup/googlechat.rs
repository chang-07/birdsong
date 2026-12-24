//! Setup panel for Google Chat. See `birdsong_chats::googlechat` for the connector.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::runtime::Handle;

#[allow(unused_imports)]
use crate::zoom::px;

use super::ChatSetupEvent;
use crate::accounts::note;
use crate::theme::Theme;

pub struct GoogleChatSetup {
    #[allow(dead_code)]
    rt: Handle,
}

impl EventEmitter<ChatSetupEvent> for GoogleChatSetup {}

impl GoogleChatSetup {
    pub fn new(rt: Handle, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { rt }
    }
}

impl Render for GoogleChatSetup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        div().flex().flex_col().gap(px(12.)).child(note(&t, "Google Chat support is coming soon."))
    }
}
