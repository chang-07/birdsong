//! Microsoft Teams connector.

use std::sync::Arc;

use birdsong_core::{AccountConfig, Connector};

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    anyhow::bail!("Microsoft Teams support is not built yet (account \"{}\")", config.label)
}
