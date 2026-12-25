pub mod avatars;
pub mod beeper;
pub mod crypto;
pub mod cryptolog;
pub mod dispatch;
pub mod matrix;
pub mod media;
pub mod naming;
mod readstate;
pub mod setup;
pub mod ssss;
pub mod transport;

use std::sync::Arc;

use birdsong_core::{AccountConfig, ConfigKind, Connector};

pub use beeper::{BeeperClient, BeeperConnector};
pub use crypto::ImportResult;
pub use matrix::MatrixConnector;
pub use transport::MatrixError;

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    match config.kind {
        ConfigKind::Matrix => {
            let homeserver = config
                .homeserver
                .as_deref()
                .and_then(|h| url::Url::parse(h).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https") && !u.cannot_be_a_base())
                .ok_or_else(|| anyhow::anyhow!("account \"{}\" is missing a valid homeserver URL", config.label))?;
            Ok(Arc::new(MatrixConnector::new(config.account(), homeserver, &config.id)))
        }
        ConfigKind::Beeper => {
            let client = BeeperClient::from_keychain().ok_or_else(|| {
                anyhow::anyhow!(
                    "Beeper account \"{}\" has no token in the keychain (service beeper-desktop-api)",
                    config.label
                )
            })?;
            client.serve_media();
            Ok(Arc::new(BeeperConnector::new(config.account(), client)))
        }
        other => anyhow::bail!("birdsong-matrix does not handle {other:?} accounts"),
    }
}

pub fn as_matrix(c: &dyn Connector) -> Option<&MatrixConnector> {
    c.as_any().downcast_ref::<MatrixConnector>()
}

pub fn as_beeper(c: &dyn Connector) -> Option<&BeeperConnector> {
    c.as_any().downcast_ref::<BeeperConnector>()
}

#[cfg(test)]
mod tests;
