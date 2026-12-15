use std::sync::Arc;

use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{AccountConfig, AuthMethod, ConfigKind, ServerConfig};
use serde::Serialize;

use crate::autodiscovery;
use crate::clients::{AppCredentials, nonempty};
use crate::connector::imap_security_for_port;
use crate::credentials::{Grant, ResolvedSecret, SecretStore};
use crate::imap::ImapClient;
use crate::net::Security;
use crate::oauth::{OAuthClient, OAuthError, OAuthProvider, OAuthTokens, UrlOpener};
use crate::smtp::{SmtpClient, security_for_port};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TestResult {
    pub can_receive: bool,
    pub can_send: bool,
    pub receive_error: Option<String>,
    pub send_error: Option<String>,
    pub message_count: Option<u32>,
}

impl TestResult {
    pub fn succeeded(&self) -> bool {
        self.can_receive
    }
}

pub async fn test_mail(
    imap: &ServerConfig,
    smtp: Option<&ServerConfig>,
    mailbox: &str,
    secret: &ResolvedSecret,
) -> TestResult {
    test_mail_with(imap, smtp, mailbox, secret, None).await
}

pub(crate) async fn test_mail_with(
    imap: &ServerConfig,
    smtp: Option<&ServerConfig>,
    mailbox: &str,
    secret: &ResolvedSecret,
    security: Option<Security>,
) -> TestResult {
    let mut result = TestResult::default();
    let port = imap.port_or(993);
    let receive = async {
        let mut c = ImapClient::connect(&imap.host, port, security.unwrap_or_else(|| imap_security_for_port(port))).await?;
        let outcome = async {
            match secret {
                ResolvedSecret::Password(p) => c.login(&imap.user, p).await?,
                ResolvedSecret::AccessToken(t) => c.authenticate_oauth(&imap.user, t).await?,
            }
            c.select(mailbox).await?;
            anyhow::Ok(c.exists)
        }
        .await;
        match &outcome {
            Ok(_) => c.logout().await,
            Err(_) => c.close().await,
        }
        outcome
    };
    match receive.await {
        Ok(count) => {
            result.can_receive = true;
            result.message_count = Some(count);
        }
        Err(e) => {
            result.receive_error = Some(format!("{e:#}"));
            return result;
        }
    }
    let Some(smtp) = smtp else { return result };
    let port = smtp.port_or(465);
    match SmtpClient::open_with(&smtp.host, port, security.unwrap_or_else(|| security_for_port(port)), &smtp.user, secret)
        .await
    {
        Ok(c) => {
            c.quit().await;
            result.can_send = true;
        }
        Err(e) => result.send_error = Some(e.to_string()),
    }
    result
}

#[derive(Debug, Clone)]
pub struct Connected {
    pub config: AccountConfig,
    pub test: TestResult,
}

impl Connected {
    pub fn status_line(&self) -> String {
        let count = self.test.message_count.map(|n| format!(" Syncing {n} messages.")).unwrap_or_default();
        if self.config.auth_method() == AuthMethod::Password && self.config.smtp.is_none() {
            format!("Connected.{count} This account is receive-only.")
        } else {
            format!("Connected {}.{count}", self.config.address)
        }
    }
}

fn base_config(id: String, label: &str, address: &str) -> AccountConfig {
    AccountConfig {
        id,
        kind: ConfigKind::Imap,
        label: label.into(),
        color: None,
        address: address.into(),
        display_name: Some(address.split('@').next().unwrap_or_default().into()),
        auth: None,
        imap: None,
        smtp: None,
        mailbox: Some("INBOX".into()),
        backfill: Some(80),
        oauth_client_id: None,
        oauth_provider: None,
        homeserver: None,
        presents_as: None,
        live_interval: None,
        network: None,
    }
}

fn server(host: &str, port: u16, user: &str) -> ServerConfig {
    ServerConfig { host: host.into(), port: Some(i64::from(port)), user: user.into(), password: None }
}

/// For a sign-in that waits on an admin: the accounts already here are as they were.
fn nothing_added(e: OAuthError) -> anyhow::Error {
    if e.needs_admin() { anyhow::anyhow!("{e} No account was added, and the ones you have are unchanged.") } else { e.into() }
}

/// Google sign-in: browser consent, then the address comes from the id_token.
pub async fn connect_google(
    apps: &AppCredentials,
    open: &UrlOpener,
    secrets: &Arc<dyn SecretStore>,
) -> anyhow::Result<Connected> {
    let Some(client_id) = nonempty(&apps.google_client_id) else {
        anyhow::bail!("Set up a Google OAuth client first.")
    };
    let client_secret = nonempty(&apps.google_client_secret).map(String::from);
    let client = OAuthClient::new(OAuthProvider::google(), client_id, client_secret.clone());
    let tokens = client.authorize(None, open).await.map_err(nothing_added)?;
    let Some(refresh) = tokens.refresh_token.clone() else {
        anyhow::bail!(
            "Google returned no refresh token, so the sign-in would not survive a restart. Remove Birdsong (or your app's name) at myaccount.google.com/permissions and try again."
        )
    };
    let Some(address) = tokens.email.clone() else {
        anyhow::bail!("Google did not say which account signed in. Make sure the OAuth consent screen includes the email scope.")
    };
    let imap = server("imap.gmail.com", 993, &address);
    let smtp = server("smtp.gmail.com", 465, &address);
    let test = test_mail(&imap, Some(&smtp), "INBOX", &ResolvedSecret::AccessToken(tokens.access_token.clone())).await;
    if !test.succeeded() {
        anyhow::bail!(
            "{}  If this mentions IMAP being disabled, enable it in Gmail settings.",
            test.receive_error.clone().unwrap_or_else(|| "Could not open the mailbox.".into())
        );
    }
    let id = AccountConfig::make_id("gmail", &address);
    let grant = Grant { client_id: client_id.into(), client_secret: client_secret.clone(), refresh_token: refresh };
    secrets.set(&secrets::key(&id, Purpose::OauthRefresh), &grant.encode()?)?;
    // Linking a calendar reads this copy.
    if let Some(s) = &client_secret {
        secrets.set(&secrets::key(&id, Purpose::OauthClientSecret), s)?;
    }
    let mut config = base_config(id, "Gmail", &address);
    config.auth = Some(AuthMethod::Oauth);
    config.imap = Some(imap);
    config.smtp = test.can_send.then_some(smtp);
    config.oauth_client_id = Some(client_id.into());
    Ok(Connected { config, test })
}

pub async fn connect_microsoft(
    apps: &AppCredentials,
    address: &str,
    open: &UrlOpener,
    secrets: &Arc<dyn SecretStore>,
) -> anyhow::Result<Connected> {
    let Some(client_id) = nonempty(&apps.microsoft_client_id) else {
        anyhow::bail!("Set up a Microsoft app registration first.")
    };
    let email = address.trim().to_lowercase();
    let tokens: OAuthTokens =
        OAuthClient::new(OAuthProvider::microsoft(), client_id, None)
            .authorize(Some(&email), open)
            .await
            .map_err(nothing_added)?;
    let Some(refresh) = tokens.refresh_token.clone() else {
        anyhow::bail!("Microsoft returned no refresh token. Check that offline_access is in the app's API permissions.")
    };
    let imap = server("outlook.office365.com", 993, &email);
    let smtp = server("smtp.office365.com", 587, &email);
    let test = test_mail(&imap, Some(&smtp), "INBOX", &ResolvedSecret::AccessToken(tokens.access_token.clone())).await;
    if !test.succeeded() {
        anyhow::bail!(
            "{} Work and school accounts sometimes need an admin to allow IMAP.",
            test.receive_error.clone().unwrap_or_else(|| "Could not open the mailbox.".into())
        );
    }
    let id = AccountConfig::make_id("outlook", &email);
    let grant = Grant { client_id: client_id.into(), client_secret: None, refresh_token: refresh };
    secrets.set(&secrets::key(&id, Purpose::OauthRefresh), &grant.encode()?)?;
    let mut config = base_config(id, "Outlook", &email);
    config.auth = Some(AuthMethod::Oauth);
    config.oauth_provider = Some("microsoft".into());
    config.oauth_client_id = Some(client_id.into());
    config.imap = Some(imap);
    config.smtp = test.can_send.then_some(smtp);
    config.color = Some("#0F6CBD".into());
    Ok(Connected { config, test })
}

/// Hand-entered server fields; any `None` falls back to autodiscovery.
#[derive(Debug, Clone, Default)]
pub struct ServerOverrides {
    pub imap_host: Option<String>,
    pub imap_port: Option<u16>,
    pub username: Option<String>,
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
}

#[derive(Debug, Clone)]
pub enum PasswordOutcome {
    Connected(Box<Connected>),
    /// Sign-in failed; the UI should reveal server fields prefilled with `guess`.
    Failed { error: String, guess: ServerOverrides },
}

pub async fn connect_password(
    address: &str,
    password: &str,
    label: Option<&str>,
    overrides: Option<&ServerOverrides>,
    secrets: &Arc<dyn SecretStore>,
) -> anyhow::Result<PasswordOutcome> {
    if !address.contains('@') {
        anyhow::bail!("That does not look like an email address.");
    }
    let discovered = autodiscovery::settings(address).await;
    let o = overrides.cloned().unwrap_or_default();
    let manual = overrides.is_some();
    let host = o.imap_host.filter(|h| !h.is_empty()).unwrap_or_else(|| discovered.imap_host.clone());
    let port = o.imap_port.unwrap_or(if manual { 993 } else { discovered.imap_port });
    let user = o.username.filter(|u| !u.is_empty()).unwrap_or_else(|| discovered.username.clone());
    let out_host = if manual { o.smtp_host.unwrap_or_default() } else { discovered.smtp_host.clone().unwrap_or_default() };
    let out_port = o.smtp_port.unwrap_or(if manual { 465 } else { discovered.smtp_port.unwrap_or(465) });

    let imap = server(&host, port, &user);
    let smtp = (!out_host.is_empty() && discovered.sending_unavailable_reason.is_none())
        .then(|| server(&out_host, out_port, &user));
    let test = test_mail(&imap, smtp.as_ref(), "INBOX", &ResolvedSecret::Password(password.into())).await;
    if !test.succeeded() {
        return Ok(PasswordOutcome::Failed {
            error: test.receive_error.unwrap_or_else(|| "Could not sign in.".into()),
            guess: ServerOverrides {
                imap_host: Some(host),
                imap_port: Some(port),
                username: Some(user),
                smtp_host: Some(out_host),
                smtp_port: Some(out_port),
            },
        });
    }
    let domain = autodiscovery::domain(address);
    let id = AccountConfig::make_id(&domain, address);
    secrets.set(&secrets::key(&id, Purpose::Imap), password)?;
    if smtp.is_some() {
        secrets.set(&secrets::key(&id, Purpose::Smtp), password)?;
    }
    let mut config = base_config(id, label.unwrap_or(&domain), &address.to_lowercase());
    config.display_name = Some(discovered.display_name);
    config.auth = Some(AuthMethod::Password);
    config.imap = Some(imap);
    config.smtp = if test.can_send { smtp } else { None };
    Ok(PasswordOutcome::Connected(Box::new(Connected { config, test })))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::credentials::tests::MemorySecrets;
    use crate::oauth::tests::refusing_browser;

    #[tokio::test]
    async fn a_first_sign_in_that_needs_an_admin_adds_nothing() {
        let apps = AppCredentials { microsoft_client_id: Some("ours".into()), ..Default::default() };
        let store = Arc::new(MemorySecrets::default());
        let secrets: Arc<dyn SecretStore> = store.clone();
        let open = refusing_browser("consent_required", "AADSTS65001: not consented");
        let e = connect_microsoft(&apps, "pat@example.test", &open, &secrets).await.unwrap_err().to_string();
        assert!(e.contains("IT admin to approve") && e.contains("unchanged"), "{e}");
        assert!(store.0.lock().is_empty());
    }
}
