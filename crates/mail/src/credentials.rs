use std::sync::Arc;

use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{AccountConfig, AuthMethod};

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

pub struct CredentialResolver {
    config: AccountConfig,
    secrets: Arc<dyn SecretStore>,
    cached: tokio::sync::Mutex<Option<OAuthTokens>>,
    provider_override: Option<OAuthProvider>,
}

impl CredentialResolver {
    pub fn new(config: AccountConfig, secrets: Arc<dyn SecretStore>) -> Self {
        Self { config, secrets, cached: tokio::sync::Mutex::new(None), provider_override: None }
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
        let Some(client_id) = &self.config.oauth_client_id else {
            anyhow::bail!("account \"{}\" has no OAuth client id", self.config.label)
        };
        let refresh_key = secrets::key(&self.config.id, Purpose::OauthRefresh);
        let Some(refresh_token) = self.secrets.get(&refresh_key) else {
            anyhow::bail!("\"{}\" is not signed in \u{2014} open Accounts and reconnect", self.config.label)
        };
        let client_secret = self.secrets.get(&secrets::key(&self.config.id, Purpose::OauthClientSecret));
        let provider =
            self.provider_override.clone().unwrap_or_else(|| OAuthProvider::named(self.config.oauth_provider.as_deref()));
        let tokens = OAuthClient::new(provider, client_id.clone(), client_secret).refresh(&refresh_token).await?;
        if let Some(rotated) = &tokens.refresh_token
            && *rotated != refresh_token
        {
            let _ = self.secrets.set(&refresh_key, rotated);
        }
        let access = tokens.access_token.clone();
        *cached = Some(tokens);
        Ok(access)
    }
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

    #[tokio::test]
    async fn oauth_without_refresh_token_errors() {
        let r = CredentialResolver::new(config(AuthMethod::Oauth), Arc::new(MemorySecrets::default()));
        let e = r.imap_auth().await.unwrap_err().to_string();
        assert!(e.contains("not signed in"), "{e}");
    }
}
