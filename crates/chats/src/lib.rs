//! Built-in connectors for chat platforms that offer an official API:
//! Telegram, Slack, Microsoft Teams and Google Chat. Platforms without one
//! (WhatsApp, Instagram, Messenger, Discord) stay on Beeper.
//!
//! Each platform lives in its own module and exposes `connector(config)`.

use std::sync::Arc;

use birdsong_core::{AccountConfig, ConfigKind, Connector};

pub mod googlechat;
pub mod slack;
pub mod teams;
pub mod telegram;

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    match config.kind {
        ConfigKind::Telegram => telegram::connector(config),
        ConfigKind::Slack => slack::connector(config),
        ConfigKind::Teams => teams::connector(config),
        ConfigKind::Googlechat => googlechat::connector(config),
        other => anyhow::bail!("birdsong-chats does not handle {other:?} accounts"),
    }
}
