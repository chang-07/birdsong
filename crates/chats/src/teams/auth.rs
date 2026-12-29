//! Teams sign-in. It reuses the Microsoft app registration saved for Outlook
//! (`AppCredentials::microsoft_client_id`) and the mail crate's OAuth client,
//! but asks for Microsoft Graph chat scopes and signs in through the
//! `organizations` authority: Graph only serves Teams chats to work or school
//! accounts, so a personal account is turned away at Microsoft's sign-in page.

use std::sync::Arc;

use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{AccountConfig, AuthMethod, ConfigKind};
use birdsong_mail::credentials::{CredentialResolver, SecretStore};
use birdsong_mail::{AppCredentials, OAuthClient, OAuthProvider, UrlOpener};
use parking_lot::Mutex;

use super::graph::{GraphClient, GraphError, StaticToken, TokenSource};
use super::map::Me;

/// Delegated Graph permissions. None of them needs admin consent by default,
/// but an organization can require it for every app.
pub const SCOPES: &str =
    "https://graph.microsoft.com/Chat.ReadWrite https://graph.microsoft.com/User.Read offline_access openid email profile";

/// The permissions to add to the app registration, as Entra lists them.
pub const PERMISSIONS: [&str; 5] = ["Chat.ReadWrite", "User.Read", "offline_access", "openid", "email"];

pub const COLOR: &str = "#5B5FC7";

pub fn provider() -> OAuthProvider {
    OAuthProvider {
        authorization_endpoint: "https://login.microsoftonline.com/organizations/oauth2/v2.0/authorize".into(),
        token_endpoint: "https://login.microsoftonline.com/organizations/oauth2/v2.0/token".into(),
        scope: SCOPES.into(),
        sends_scope_on_refresh: true,
    }
}

/// Turns a Microsoft sign-in error (`AADSTS…`) into advice.
pub fn explain_sign_in(error: &str) -> String {
    let e = error.to_lowercase();
    let advice = if e.contains("aadsts65001") || e.contains("aadsts90094") || e.contains("admin approval") || e.contains("consent") {
        "Your organization requires an admin to approve Birdsong. Ask your Microsoft 365 admin to grant consent for the app registration's Chat.ReadWrite and User.Read permissions."
    } else if e.contains("aadsts50020") || e.contains("aadsts50194") || e.contains("personal") || e.contains("msa") {
        "Teams chats need a work or school Microsoft account. Personal Microsoft accounts (Outlook.com, Hotmail, Live) cannot use Teams through Microsoft Graph."
    } else if e.contains("aadsts700016") {
        "Microsoft does not know this app registration. Check the Application (client) ID, and that the app allows accounts in any organizational directory."
    } else if e.contains("aadsts50011") || e.contains("redirect uri") {
        "The app registration needs a Public client/native redirect URI of http://localhost."
    } else if e.contains("aadsts7000218") || e.contains("client_secret") {
        "In the app registration, open Authentication and turn on Allow public client flows."
    } else {
        return error.to_string();
    };
    format!("{advice} ({error})")
}

pub struct SignedIn {
    pub config: AccountConfig,
    pub message: String,
}

pub fn account_config(me: &Me, client_id: &str) -> AccountConfig {
    let address = me.address();
    AccountConfig {
        id: AccountConfig::make_id("teams", &address),
        kind: ConfigKind::Teams,
        label: "Teams".into(),
        color: Some(COLOR.into()),
        display_name: me.display_name.clone(),
        address,
        auth: Some(AuthMethod::Oauth),
        imap: None,
        smtp: None,
        mailbox: None,
        backfill: None,
        oauth_client_id: Some(client_id.into()),
        oauth_provider: Some("microsoft".into()),
        homeserver: None,
        presents_as: None,
        live_interval: None,
        space: None,
    }
}

/// Reads `/me` and one chat, so a missing permission or a personal account
/// fails now instead of after the account is saved.
pub async fn verify(graph: &GraphClient) -> anyhow::Result<Me> {
    let me: Me = graph.get("me", &[("$select", "id,displayName,mail,userPrincipalName")]).await?;
    if me.id.is_empty() || me.address().is_empty() {
        anyhow::bail!("Microsoft did not say which account signed in.");
    }
    let probe: anyhow::Result<serde_json::Value> = graph.get("me/chats", &[("$top", "1")]).await;
    if let Err(e) = probe {
        if let Some(g) = e.downcast_ref::<GraphError>()
            && (g.status == 400 || g.status == 404)
            && !g.is_personal_account()
        {
            anyhow::bail!(
                "Microsoft Graph refused to list Teams chats. This usually means a personal Microsoft account or an account without a Teams licence. ({g})"
            );
        }
        return Err(e);
    }
    Ok(me)
}

pub async fn connect(apps: &AppCredentials, open: &UrlOpener, secrets: &Arc<dyn SecretStore>) -> anyhow::Result<SignedIn> {
    let Some(client_id) = apps.microsoft_client_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        anyhow::bail!("Set up a Microsoft app registration first.")
    };
    let tokens = OAuthClient::new(provider(), client_id, None)
        .authorize(None, open)
        .await
        .map_err(|e| anyhow::anyhow!(explain_sign_in(&e.0)))?;
    let Some(refresh) = tokens.refresh_token.clone() else {
        anyhow::bail!("Microsoft returned no refresh token. Add offline_access to the app registration's API permissions.")
    };
    let graph = GraphClient::new(Arc::new(StaticToken(tokens.access_token.clone())))?;
    let me = verify(&graph).await?;
    let config = account_config(&me, client_id);
    secrets.set(&secrets::key(&config.id, Purpose::OauthRefresh), &refresh)?;
    let message = format!("Connected {}.", config.address);
    Ok(SignedIn { config, message })
}

/// Access tokens for a saved account, refreshed through the mail crate's
/// `CredentialResolver` (shared refresh lock, rotated refresh tokens).
pub struct AccountTokens {
    config: AccountConfig,
    secrets: Arc<dyn SecretStore>,
    resolver: Mutex<Arc<CredentialResolver>>,
}

impl AccountTokens {
    pub fn new(config: AccountConfig, secrets: Arc<dyn SecretStore>) -> Self {
        let resolver = Mutex::new(Arc::new(Self::resolver(&config, &secrets)));
        Self { config, secrets, resolver }
    }

    fn resolver(config: &AccountConfig, secrets: &Arc<dyn SecretStore>) -> CredentialResolver {
        CredentialResolver::new(config.clone(), secrets.clone()).with_provider(provider())
    }
}

#[async_trait::async_trait]
impl TokenSource for AccountTokens {
    async fn token(&self) -> anyhow::Result<String> {
        let resolver = self.resolver.lock().clone();
        resolver.access_token().await
    }

    fn invalidate(&self) {
        *self.resolver.lock() = Arc::new(Self::resolver(&self.config, &self.secrets));
    }
}
