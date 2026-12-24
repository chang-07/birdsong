//! Setup panel for Microsoft Teams. See `birdsong_chats::teams` for the connector.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::runtime::Handle;

#[allow(unused_imports)]
use crate::zoom::px;

use super::ChatSetupEvent;
use crate::accounts::note;
use crate::theme::Theme;

pub struct TeamsSetup {
    #[allow(dead_code)]
    rt: Handle,
}

impl EventEmitter<ChatSetupEvent> for TeamsSetup {}

impl TeamsSetup {
    pub fn new(rt: Handle, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { rt }
    }
}

impl Render for TeamsSetup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        div().flex().flex_col().gap(px(12.)).child(note(&t, "Microsoft Teams support is coming soon."))
    }
}
