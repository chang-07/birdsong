//! Telegram connector, built on Telegram's official client API (MTProto)
//! through the pure-Rust `grammers` crates.
//!
//! - `keys`: the app's api_id / api_hash from my.telegram.org.
//! - `login`: phone number, code and password sign-in for the setup panel.
//! - `session`: the signed-in session, saved in the secrets folder.
//! - `connector`: backfill and live sync.
//! - `map`: pure mapping from Telegram data to Birdsong's model.

use std::sync::Arc;

use birdsong_core::{AccountConfig, Connector};

mod connector;
pub mod keys;
pub mod login;
pub mod map;
mod net;
pub mod session;

pub use connector::TelegramConnector;
pub use keys::AppKeys;
pub use login::{Login, SignedIn, Step};

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    Ok(Arc::new(TelegramConnector::new(config.account())))
}
