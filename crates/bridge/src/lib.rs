//! Chat networks without Beeper, through the `birdsong-bridge` helper program. One helper
//! process serves one account; `bridge/PROTOCOL.md` describes what the two say.
//!
//! The async functions start processes, so call them on the tokio runtime.

mod login;
mod networks;
mod step;

use std::sync::Arc;

use birdsong_core::{AccountConfig, Connector};

pub use login::{Login, remove};
pub use networks::{NETWORKS, Network, available, network};
pub use step::{CookieField, CookieRequest, CookieSource, Field, FieldOption, Flow, InitialCookie, Step};

pub fn connector(_config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    anyhow::bail!("not implemented")
}
