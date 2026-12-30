//! Google Chat sign-in. It reuses the Google OAuth client that Gmail setup
//! saves (`AppCredentials`), with the Chat API scopes instead of Gmail's.

use std::sync::Arc;

use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{AccountConfig, AuthMethod, ConfigKind};
use birdsong_mail::{AppCredentials, OAuthClient, OAuthProvider, SecretStore, UrlOpener};

use super::api::{Api, HttpTransport, StaticToken};
use super::map::is_consumer_address;

/// User-auth scopes. `chat.messages` covers reading and sending;
/// `chat.users.readstate` reads and sets the read marker; `openid email` give
/// the account address and the user id that marks our own messages.
pub const SCOPES: [&str; 6] = [
    "https://www.googleapis.com/auth/chat.spaces.readonly",
    "https://www.googleapis.com/auth/chat.messages",
    "https://www.googleapis.com/auth/chat.memberships.readonly",
    "https://www.googleapis.com/auth/chat.users.readstate",
    "openid",
    "email",
];

/// The short scope names to add on the consent screen's Data access page.
pub const CONSENT_SCOPES: [&str; 4] = ["chat.spaces.readonly", "chat.messages", "chat.memberships.readonly", "chat.users.readstate"];

pub const COLOR: &str = "#00897B";

pub fn provider() -> OAuthProvider {
    OAuthProvider { scope: SCOPES.join(" "), ..OAuthProvider::google() }
}

pub const CONSUMER_MESSAGE: &str = "is a personal Google account. The Google Chat API works only with Google Workspace (work or school) accounts. Sign in with a Workspace account instead.";

#[derive(Debug, Clone)]
pub struct Connected {
    pub config: AccountConfig,
    pub message: String,
}

pub fn config(address: &str, client_id: &str) -> AccountConfig {
    AccountConfig {
        id: AccountConfig::make_id("googlechat", address),
        kind: ConfigKind::Googlechat,
        label: "Google Chat".into(),
        color: Some(COLOR.into()),
        address: address.into(),
        display_name: None,
        auth: Some(AuthMethod::Oauth),
        imap: None,
        smtp: None,
        mailbox: None,
        backfill: Some(super::DEFAULT_BACKFILL as i64),
        oauth_client_id: Some(client_id.into()),
        oauth_provider: Some("google".into()),
        homeserver: None,
        presents_as: None,
        live_interval: None,
        space: None,
    }
}

/// Browser consent, then one test call to the Chat API, then the tokens are
/// saved. Nothing is saved when any step fails.
pub async fn connect(apps: &AppCredentials, open: &UrlOpener, secrets: &Arc<dyn SecretStore>) -> anyhow::Result<Connected> {
    let Some(client_id) = apps.google_client_id.as_deref().filter(|s| !s.is_empty()) else {
        anyhow::bail!("Set up a Google OAuth client first.")
    };
    let client_secret = apps.google_client_secret.clone().filter(|s| !s.is_empty());
    let tokens = OAuthClient::new(provider(), client_id, client_secret.clone()).authorize(None, open).await?;
    let Some(refresh) = tokens.refresh_token.clone() else {
        anyhow::bail!(
            "Google returned no refresh token, so the sign-in would not survive a restart. Remove the app at myaccount.google.com/permissions and try again."
        )
    };
    let Some(address) = tokens.email.clone() else {
        anyhow::bail!("Google did not say which account signed in. Make sure the consent screen includes the email scope.")
    };
    if is_consumer_address(&address) {
        anyhow::bail!("{address} {CONSUMER_MESSAGE}");
    }
    let api = Api::new(Arc::new(HttpTransport::new()), Arc::new(StaticToken(tokens.access_token.clone())));
    let spaces = api.spaces(1).await.map_err(|e| anyhow::anyhow!("Signed in as {address}, but the Chat API test failed. {e}"))?;
    let me = api.user_info().await?;
    if me.sub.is_empty() {
        anyhow::bail!("Google did not return a user id for {address}.");
    }

    let config = config(&address, client_id);
    secrets.set(&secrets::key(&config.id, Purpose::OauthRefresh), &refresh)?;
    if let Some(s) = &client_secret {
        secrets.set(&secrets::key(&config.id, Purpose::OauthClientSecret), s)?;
    }
    let count = spaces.items.len();
    let more = if spaces.complete { "" } else { "+" };
    let message = format!("Connected {address}. Found {count}{more} conversations.");
    Ok(Connected { config, message })
}
