use std::path::{Path, PathBuf};
use std::sync::Arc;

use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{AccountConfig, AuthMethod, ConfigKind, ServerConfig};
use serde::{Deserialize, Serialize};

use crate::autodiscovery;
use crate::connector::imap_security_for_port;
use crate::credentials::{ResolvedSecret, SecretStore};
use crate::imap::ImapClient;
use crate::net::Security;
use crate::oauth::{OAuthClient, OAuthProvider, OAuthTokens, UrlOpener};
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

/// The installation's OAuth app registrations. The Swift app kept these in
/// UserDefaults; here they live in a small JSON file next to config.json.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCredentials {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microsoft_client_id: Option<String>,
}

impl AppCredentials {
    pub fn default_path() -> PathBuf {
        birdsong_core::paths::support_dir().join("oauth-clients.json")
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(self)?)?;
            f.sync_all()?;
        }
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn google_configured(&self) -> bool {
        nonempty(&self.google_client_id).is_some() && nonempty(&self.google_client_secret).is_some()
    }

    pub fn set_google(&mut self, client_id: &str, client_secret: &str) -> anyhow::Result<()> {
        let id = client_id.trim();
        let secret = client_secret.trim();
        if id.is_empty() || secret.is_empty() {
            anyhow::bail!("Enter both the client ID and the client secret.");
        }
        if !id.ends_with(".apps.googleusercontent.com") {
            anyhow::bail!(
                "That does not look like a Google client ID \u{2014} it should end in .apps.googleusercontent.com"
            );
        }
        self.google_client_id = Some(id.into());
        self.google_client_secret = Some(secret.into());
        Ok(())
    }

    pub fn set_microsoft(&mut self, client_id: &str) {
        let id = client_id.trim();
        self.microsoft_client_id = (!id.is_empty()).then(|| id.into());
    }
}

fn nonempty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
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
        // Never the address's local part: it would greet the user as "jsmith" and become the From name.
        display_name: None,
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
        space: None,
    }
}

fn server(host: &str, port: u16, user: &str) -> ServerConfig {
    ServerConfig { host: host.into(), port: Some(i64::from(port)), user: user.into(), password: None }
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
    let tokens = client.authorize(None, open).await?;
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
    secrets.set(&secrets::key(&id, Purpose::OauthRefresh), &refresh)?;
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
        OAuthClient::new(OAuthProvider::microsoft(), client_id, None).authorize(Some(&email), open).await?;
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
    secrets.set(&secrets::key(&id, Purpose::OauthRefresh), &refresh)?;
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
    config.display_name = birdsong_core::names::display_name(Some(&discovered.display_name), address);
    config.auth = Some(AuthMethod::Password);
    config.imap = Some(imap);
    config.smtp = if test.can_send { smtp } else { None };
    Ok(PasswordOutcome::Connected(Box::new(Connected { config, test })))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn app_credentials_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oauth-clients.json");
        let mut a = AppCredentials::default();
        assert!(a.set_google("nope", "s").is_err());
        a.set_google(" 123.apps.googleusercontent.com ", "sec").unwrap();
        a.set_microsoft("ms-id");
        a.save(&path).unwrap();
        let b = AppCredentials::load(&path);
        assert_eq!(a, b);
        assert!(b.google_configured());
        assert_eq!(AppCredentials::load(&dir.path().join("missing")), AppCredentials::default());
    }
}
