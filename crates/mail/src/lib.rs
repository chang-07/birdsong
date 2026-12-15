pub mod applemail;
pub mod autodiscovery;
pub mod connector;
pub mod credentials;
pub mod imap;
pub mod lean;
pub mod mime;
pub mod net;
pub mod oauth;
pub mod reader;
pub mod refresh_lock;
pub mod setup;
pub mod smtp;

use std::sync::Arc;

use birdsong_core::{AccountConfig, ConfigKind, Connector};

pub use applemail::AppleMailConnector;
pub use autodiscovery::MailServerSettings;
pub use connector::ImapConnector;
pub use credentials::{CoreSecrets, CredentialResolver, ResolvedAuth, ResolvedSecret, SecretStore};
pub use oauth::{OAuthClient, OAuthProvider, OAuthTokens, UrlOpener};
pub use setup::{AppCredentials, Connected, PasswordOutcome, ServerOverrides, TestResult};

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    connector_with_secrets(config, credentials::core_secrets())
}

pub fn apple_mail(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    if config.kind != ConfigKind::Applemail {
        anyhow::bail!("account \"{}\" is not an Apple Mail account", config.label);
    }
    Ok(Arc::new(AppleMailConnector::new(config.account())))
}

pub fn connector_with_secrets(config: &AccountConfig, secrets: Arc<dyn SecretStore>) -> anyhow::Result<Arc<dyn Connector>> {
    if config.kind != ConfigKind::Imap {
        anyhow::bail!("account \"{}\" is not an IMAP account", config.label);
    }
    Ok(Arc::new(ImapConnector::new(config, secrets)?))
}

#[cfg(test)]
mod e2e;
