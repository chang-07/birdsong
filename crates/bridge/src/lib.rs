//! Chat networks without Beeper, through the `birdsong-bridge` helper program. One helper
//! process serves one account; `bridge/PROTOCOL.md` describes what the two say.
//!
//! The async functions start processes, so call them on the tokio runtime.

mod connector;
mod gate;
mod login;
mod media;
mod networks;
mod process;
mod protocol;
mod step;

use std::sync::Arc;

use birdsong_core::{AccountConfig, Connector};

pub use login::{Login, remove};
pub use networks::{NETWORKS, Network, available, network};
pub use protocol::BridgeError;
pub use step::{CookieField, CookieRequest, CookieSource, Field, FieldOption, Flow, InitialCookie, Step};

/// A connector for a `ConfigKind::Bridge` account. It succeeds without the helper program
/// and then reports that as the account's error, so the account stays visible.
pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    Ok(Arc::new(connector::BridgeConnector::new(config)?))
}
