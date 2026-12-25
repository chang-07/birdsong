#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing))]

pub mod avatars;
pub mod calendar;
pub mod calendar_join;
pub mod calendar_links;
pub mod contacts;
pub mod demo;
pub mod disk_access;
pub mod emoji;
pub mod fold;
pub mod imessage;
pub mod read_requests;
mod shortcodes;
mod sql;
pub mod typedstream;
pub mod whatsapp;

use std::sync::Arc;

use anyhow::bail;
use birdsong_core::{AccountConfig, ConfigKind, Connector};

pub use avatars::AvatarDirectory;
pub use calendar::{CalendarAccess, Event};
pub use calendar_links::{CalendarLink, CalendarLinks, Provider};
pub use demo::DemoConnector;
pub use emoji::{EmojiMatch, active_token, expand_closed_shortcode, fuzzy_score, matches as emoji_matches, replacing_token};
pub use imessage::{IMessageConnector, Reader as IMessageReader};

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    match config.kind {
        ConfigKind::Imessage => Ok(Arc::new(IMessageConnector::new(config.account()))),
        ConfigKind::Whatsapp => Ok(Arc::new(whatsapp::WhatsAppConnector::new(config.account()))),
        ConfigKind::Demo => Ok(Arc::new(DemoConnector::new(config.account(), config.live_interval))),
        other => bail!("birdsong-local does not handle {other:?} accounts"),
    }
}

#[cfg(test)]
mod tests {
    use birdsong_core::AccountKind;

    use super::*;

    fn config(kind: ConfigKind) -> AccountConfig {
        serde_json::from_value(serde_json::json!({
            "id": "x", "kind": kind, "label": "L", "address": "me@example.com", "liveInterval": 0
        }))
        .unwrap()
    }

    #[test]
    fn factory() {
        let c = connector(&config(ConfigKind::Imessage)).unwrap();
        assert_eq!(c.account().kind, AccountKind::Matrix);
        assert!(c.as_any().downcast_ref::<IMessageConnector>().is_some());
        let d = connector(&config(ConfigKind::Demo)).unwrap();
        assert!(d.as_any().downcast_ref::<DemoConnector>().is_some());
        assert!(connector(&config(ConfigKind::Imap)).is_err());
    }
}
