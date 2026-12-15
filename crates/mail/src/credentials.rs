use std::path::PathBuf;
use std::sync::Arc;

use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{AccountConfig, AuthMethod};
use serde::{Deserialize, Serialize};

use crate::oauth::{OAuthClient, OAuthProvider, OAuthTokens};

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
    fn set(&self, key: &str, value: &str) -> std::io::Result<()>;
}

/// `birdsong_core::secrets`, the same files the Swift app's SecretStorage wrote.
pub struct CoreSecrets;

impl SecretStore for CoreSecrets {
    fn get(&self, key: &str) -> Option<String> {
        secrets::get(key)
    }

    fn set(&self, key: &str, value: &str) -> std::io::Result<()> {
        secrets::set(key, value)
    }
}

pub fn core_secrets() -> Arc<dyn SecretStore> {
    Arc::new(CoreSecrets)
}

/// A refresh token with the app registration it was issued to, kept as one secret so
/// that the two can never disagree. Sign-ins from before this hold the bare token; their
/// id is the account's `oauthClientID`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    #[serde(rename = "clientID")]
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub refresh_token: String,
}

impl Grant {
    pub fn encode(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    fn decode(stored: &str) -> Option<Self> {
        stored.starts_with('{').then(|| serde_json::from_str(stored).ok()).flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedSecret {
    Password(String),
    AccessToken(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAuth {
    pub username: String,
    pub secret: ResolvedSecret,
}

/// The saved sign-in can no longer be used and only the user can fix it: the
/// provider revoked the refresh token, or a rotated one could not be saved.
/// Callers should stop retrying on a timer and show the message.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct NeedsReauth(pub String);

pub struct CredentialResolver {
    config: AccountConfig,
    secrets: Arc<dyn SecretStore>,
    cached: tokio::sync::Mutex<Option<OAuthTokens>>,
    provider_override: Option<OAuthProvider>,
    /// Directory holding the cross-process refresh lock.
    lock_dir: PathBuf,
    /// The stored secret whose token the provider rejected with `invalid_grant`.
    /// While that is still what is stored we skip the network call.
    dead_refresh_token: parking_lot::Mutex<Option<String>>,
}

impl CredentialResolver {
    pub fn new(config: AccountConfig, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            config,
            secrets,
            cached: tokio::sync::Mutex::new(None),
            provider_override: None,
            lock_dir: birdsong_core::paths::support_dir(),
            dead_refresh_token: parking_lot::Mutex::new(None),
        }
    }

    pub fn with_lock_dir(mut self, dir: PathBuf) -> Self {
        self.lock_dir = dir;
        self
    }

    pub fn with_provider(mut self, provider: OAuthProvider) -> Self {
        self.provider_override = Some(provider);
        self
    }

    pub async fn imap_auth(&self) -> anyhow::Result<ResolvedAuth> {
        let Some(imap) = &self.config.imap else {
            anyhow::bail!("account \"{}\" has no IMAP settings", self.config.label)
        };
        self.auth(&imap.user, imap.password.as_deref(), Purpose::Imap).await
    }

    pub async fn smtp_auth(&self) -> anyhow::Result<ResolvedAuth> {
        let Some(smtp) = &self.config.smtp else {
            anyhow::bail!("account \"{}\" has no SMTP settings", self.config.label)
        };
        self.auth(&smtp.user, smtp.password.as_deref(), Purpose::Smtp).await
    }

    async fn auth(&self, user: &str, inline: Option<&str>, purpose: Purpose) -> anyhow::Result<ResolvedAuth> {
        match self.config.auth_method() {
            AuthMethod::Password => {
                if let Some(p) = inline.filter(|p| !p.is_empty()) {
                    return Ok(ResolvedAuth { username: user.into(), secret: ResolvedSecret::Password(p.into()) });
                }
                match self.secrets.get(&secrets::key(&self.config.id, purpose)).filter(|s| !s.is_empty()) {
                    Some(stored) => Ok(ResolvedAuth { username: user.into(), secret: ResolvedSecret::Password(stored) }),
                    None => anyhow::bail!(
                        "no password saved for \"{}\" \u{2014} open Accounts and sign in again",
                        self.config.label
                    ),
                }
            }
            AuthMethod::Oauth => {
                let token = self.access_token().await?;
                Ok(ResolvedAuth { username: user.into(), secret: ResolvedSecret::AccessToken(token) })
            }
        }
    }

    pub async fn access_token(&self) -> anyhow::Result<String> {
        let mut cached = self.cached.lock().await;
        if let Some(t) = cached.as_ref().filter(|t| !t.is_expired()) {
            return Ok(t.access_token.clone());
        }
        let refresh_key = secrets::key(&self.config.id, Purpose::OauthRefresh);
        let label = &self.config.label;
        // Serialize with other processes (the CLI) so a rotating provider never sees
        // the old token twice. Read the token only after the lock is ours.
        let _lock = match crate::refresh_lock::acquire(&self.lock_dir).await {
            Ok(lock) => Some(lock),
            Err(e) => {
                tracing::warn!(account = %self.config.id, "could not take the refresh lock: {e}");
                None
            }
        };
        let Some(stored) = self.secrets.get(&refresh_key).filter(|s| !s.is_empty()) else {
            anyhow::bail!("\"{label}\" is not signed in \u{2014} open Accounts and reconnect")
        };
        if self.dead_refresh_token.lock().as_deref() == Some(stored.as_str()) {
            return Err(NeedsReauth(reconnect_message(label)).into());
        }
        // A token only works with the id it was issued to, which the grant knows best:
        // this process may still hold the account's settings from before a move.
        let saved = Grant::decode(&stored);
        let has_grant = saved.is_some();
        let grant = match (saved, &self.config.oauth_client_id) {
            (Some(g), _) => g,
            (None, Some(id)) => Grant {
                client_id: id.clone(),
                client_secret: self.secrets.get(&secrets::key(&self.config.id, Purpose::OauthClientSecret)),
                refresh_token: stored.clone(),
            },
            (None, None) => anyhow::bail!("account \"{label}\" has no OAuth client id"),
        };
        let provider =
            self.provider_override.clone().unwrap_or_else(|| OAuthProvider::named(self.config.oauth_provider.as_deref()));
        let client = OAuthClient::new(provider, grant.client_id.clone(), grant.client_secret.clone());
        let tokens = match client.refresh(&grant.refresh_token).await {
            Ok(t) => t,
            Err(e) if e.is_invalid_grant() => {
                *self.dead_refresh_token.lock() = Some(stored);
                return Err(NeedsReauth(reconnect_message(label)).into());
            }
            // Not remembered: the same token works again once the admin approves.
            Err(e) if e.needs_admin() => return Err(NeedsReauth(format!("\"{label}\": {e}")).into()),
            Err(e) => return Err(e.into()),
        };
        let rotated = tokens.refresh_token.as_ref().filter(|t| **t != grant.refresh_token);
        let renewed = match rotated {
            Some(token) if has_grant => Some(Grant { refresh_token: token.clone(), ..grant.clone() }.encode()?),
            other => other.cloned(),
        };
        if let Some(value) = renewed
            && let Err(e) = self.secrets.set(&refresh_key, &value)
        {
            // The provider has already retired the old token, so the next refresh would
            // fail. Say so now rather than silently running on a token that will die.
            return Err(NeedsReauth(format!(
                "Birdsong could not save the renewed sign-in for \"{label}\" ({e}). Open Accounts and reconnect it."
            ))
            .into());
        }
        let access = tokens.access_token.clone();
        *cached = Some(tokens);
        Ok(access)
    }
}

fn reconnect_message(label: &str) -> String {
    format!("The sign-in for \"{label}\" expired or was revoked. Open Accounts and reconnect it.")
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use std::collections::HashMap;

    use super::*;

    #[derive(Default)]
    pub struct MemorySecrets(pub parking_lot::Mutex<HashMap<String, String>>);

    impl SecretStore for MemorySecrets {
        fn get(&self, key: &str) -> Option<String> {
            self.0.lock().get(key).cloned()
        }
        fn set(&self, key: &str, value: &str) -> std::io::Result<()> {
            self.0.lock().insert(key.into(), value.into());
            Ok(())
        }
    }

    fn config(auth: AuthMethod) -> AccountConfig {
        serde_json::from_value(serde_json::json!({
            "id": "acct-1", "kind": "imap", "label": "Test", "address": "me@example.test",
            "auth": if auth == AuthMethod::Oauth { "oauth" } else { "password" },
            "imap": {"host": "imap.example.test", "user": "me@example.test"},
            "smtp": {"host": "smtp.example.test", "user": "me@example.test", "password": "inline"},
            "oauthClientID": "cid"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn password_lookup_uses_swift_key_names() {
        let store = Arc::new(MemorySecrets::default());
        store.set("acct-1.imap", "pw").unwrap();
        let r = CredentialResolver::new(config(AuthMethod::Password), store.clone());
        assert_eq!(r.imap_auth().await.unwrap().secret, ResolvedSecret::Password("pw".into()));
        assert_eq!(r.smtp_auth().await.unwrap().secret, ResolvedSecret::Password("inline".into()));
        let empty = CredentialResolver::new(config(AuthMethod::Password), Arc::new(MemorySecrets::default()));
        assert!(empty.imap_auth().await.is_err());
    }

    /// Answers every token request with a fixed status and body, and keeps the requests.
    pub async fn fake_token_endpoint_logged(
        status: u16,
        body: String,
        like: OAuthProvider,
    ) -> (OAuthProvider, Arc<parking_lot::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let requests = log.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    got.extend_from_slice(buf.get(..n).unwrap());
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len: usize = text
                            .lines()
                            .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if got.len() >= i + 4 + len || n == 0 {
                            break;
                        }
                    }
                }
                requests.lock().push(String::from_utf8_lossy(&got).into_owned());
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let provider = OAuthProvider {
            authorization_endpoint: "https://auth.example.test/authorize".into(),
            token_endpoint: format!("http://127.0.0.1:{port}/token"),
            ..like
        };
        (provider, log)
    }

    type Requests = Arc<parking_lot::Mutex<Vec<String>>>;

    async fn fake_token_endpoint(status: u16, body: &str) -> (OAuthProvider, Requests) {
        let like = OAuthProvider { scope: "mail".into(), ..OAuthProvider::google() };
        fake_token_endpoint_logged(status, body.into(), like).await
    }

    fn oauth_resolver(
        store: Arc<dyn SecretStore>,
        provider: OAuthProvider,
        lock_dir: &std::path::Path,
    ) -> CredentialResolver {
        CredentialResolver::new(config(AuthMethod::Oauth), store)
            .with_provider(provider)
            .with_lock_dir(lock_dir.to_path_buf())
    }

    #[tokio::test]
    async fn invalid_grant_asks_to_reconnect_and_stops_retrying() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, hits) =
            fake_token_endpoint(400, r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#).await;
        let store = Arc::new(MemorySecrets::default());
        let key = secrets::key("acct-1", Purpose::OauthRefresh);
        store.set(&key, "dead").unwrap();
        let r = oauth_resolver(store.clone(), provider, dir.path());

        let e = r.access_token().await.unwrap_err();
        assert!(e.downcast_ref::<NeedsReauth>().is_some(), "{e:#}");
        assert!(e.to_string().contains("reconnect"), "{e}");
        assert_eq!(hits.lock().len(), 1);

        // Every later attempt (the connector's retry loop) is answered without the network.
        for _ in 0..3 {
            assert!(r.access_token().await.unwrap_err().downcast_ref::<NeedsReauth>().is_some());
        }
        assert_eq!(hits.lock().len(), 1);

        // Reconnecting stores a new refresh token, which is worth a new try.
        store.set(&key, "fresh").unwrap();
        let _ = r.access_token().await;
        assert_eq!(hits.lock().len(), 2);
    }

    #[tokio::test]
    async fn transient_refresh_failures_keep_retrying() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, hits) = fake_token_endpoint(503, r#"{"error":"temporarily_unavailable"}"#).await;
        let store = Arc::new(MemorySecrets::default());
        store.set(&secrets::key("acct-1", Purpose::OauthRefresh), "ok").unwrap();
        let r = oauth_resolver(store, provider, dir.path());
        for _ in 0..2 {
            let e = r.access_token().await.unwrap_err();
            assert!(e.downcast_ref::<NeedsReauth>().is_none());
        }
        assert_eq!(hits.lock().len(), 2);
    }

    pub struct ReadOnlySecrets(pub MemorySecrets);

    impl SecretStore for ReadOnlySecrets {
        fn get(&self, key: &str) -> Option<String> {
            self.0.get(key)
        }
        fn set(&self, _key: &str, _value: &str) -> std::io::Result<()> {
            Err(std::io::Error::other("disk full"))
        }
    }

    #[tokio::test]
    async fn failing_to_save_a_rotated_token_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, _) =
            fake_token_endpoint(200, r#"{"access_token":"at","refresh_token":"rotated","expires_in":3600}"#).await;
        let inner = MemorySecrets::default();
        inner.set(&secrets::key("acct-1", Purpose::OauthRefresh), "old").unwrap();
        let r = oauth_resolver(Arc::new(ReadOnlySecrets(inner)), provider, dir.path());
        let e = r.access_token().await.unwrap_err();
        assert!(e.downcast_ref::<NeedsReauth>().is_some(), "{e:#}");
        let text = e.to_string();
        assert!(text.contains("could not save") && text.contains("reconnect"), "{text}");
        assert!(text.contains("disk full"), "{text}");
    }

    #[tokio::test]
    async fn a_refresh_without_rotation_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, _) = fake_token_endpoint(200, r#"{"access_token":"at","expires_in":3600}"#).await;
        let inner = MemorySecrets::default();
        inner.set(&secrets::key("acct-1", Purpose::OauthRefresh), "old").unwrap();
        let r = oauth_resolver(Arc::new(ReadOnlySecrets(inner)), provider, dir.path());
        assert_eq!(r.access_token().await.unwrap(), "at");
    }

    #[tokio::test]
    async fn refresh_waits_for_another_process_holding_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, hits) = fake_token_endpoint(200, r#"{"access_token":"at","expires_in":3600}"#).await;
        let store = Arc::new(MemorySecrets::default());
        store.set(&secrets::key("acct-1", Purpose::OauthRefresh), "old").unwrap();
        let r = Arc::new(oauth_resolver(store, provider, dir.path()));
        let held = crate::refresh_lock::acquire_blocking(dir.path()).unwrap();
        let task = tokio::spawn({
            let r = r.clone();
            async move { r.access_token().await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(hits.lock().len(), 0, "must not refresh while the lock is held");
        drop(held);
        assert_eq!(task.await.unwrap().unwrap(), "at");
        assert_eq!(hits.lock().len(), 1);
    }

    #[tokio::test]
    async fn a_grant_refreshes_with_its_own_id_and_stays_whole_when_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, log) =
            fake_token_endpoint(200, r#"{"access_token":"at","refresh_token":"r2","expires_in":3600}"#).await;
        let store = Arc::new(MemorySecrets::default());
        let key = secrets::key("acct-1", Purpose::OauthRefresh);
        let grant = Grant { client_id: "ours".into(), client_secret: Some("s1".into()), refresh_token: "r1".into() };
        store.set(&key, &grant.encode().unwrap()).unwrap();
        // Left over from the registration the config still names; must not be mixed in.
        store.set(&secrets::key("acct-1", Purpose::OauthClientSecret), "stale").unwrap();
        oauth_resolver(store.clone(), provider, dir.path()).access_token().await.unwrap();

        let request = log.lock().last().unwrap().clone();
        assert!(request.ends_with("client_id=ours&refresh_token=r1&grant_type=refresh_token&client_secret=s1"), "{request}");
        let saved = Grant::decode(&store.get(&key).unwrap()).unwrap();
        assert!(saved == Grant { refresh_token: "r2".into(), ..grant });
    }

    #[tokio::test]
    async fn a_bare_token_keeps_the_accounts_id_and_its_format() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, log) =
            fake_token_endpoint(200, r#"{"access_token":"at","refresh_token":"r2","expires_in":3600}"#).await;
        let store = Arc::new(MemorySecrets::default());
        let key = secrets::key("acct-1", Purpose::OauthRefresh);
        store.set(&key, "r1").unwrap();
        oauth_resolver(store.clone(), provider, dir.path()).access_token().await.unwrap();
        assert!(log.lock().last().unwrap().contains("client_id=cid&refresh_token=r1"));
        assert_eq!(store.get(&key).as_deref(), Some("r2"));
    }

    #[tokio::test]
    async fn a_refresh_the_admin_blocks_says_so_and_can_recover() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, hits) =
            fake_token_endpoint(400, r#"{"error":"invalid_grant","error_description":"AADSTS65001: not consented"}"#).await;
        let store = Arc::new(MemorySecrets::default());
        store.set(&secrets::key("acct-1", Purpose::OauthRefresh), "r1").unwrap();
        let r = oauth_resolver(store, provider, dir.path());
        for tries in 1..=2 {
            let e = r.access_token().await.unwrap_err();
            assert!(e.downcast_ref::<NeedsReauth>().is_some() && e.to_string().contains("IT admin"), "{e}");
            assert_eq!(hits.lock().len(), tries);
        }
    }

    #[tokio::test]
    async fn oauth_without_refresh_token_errors() {
        let r = CredentialResolver::new(config(AuthMethod::Oauth), Arc::new(MemorySecrets::default()));
        let e = r.imap_auth().await.unwrap_err().to_string();
        assert!(e.contains("not signed in"), "{e}");
    }
}
