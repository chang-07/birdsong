//! Moving an account that signs in with another app's registration to Birdsong's.
//!
//! Nothing is written until the new sign-in has succeeded for the same address and has
//! opened the mailbox. The token and the id it was issued to are one secret file, so
//! the swap is a single rename. The account keeps its id, and with it all its mail.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;
use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{AccountConfig, AuthMethod, ConfigKind, Configuration};

use crate::clients::{AppCredentials, nonempty};
use crate::credentials::{Grant, ResolvedSecret, SecretStore};
use crate::oauth::{OAuthClient, OAuthProvider, OAuthTokens, UrlOpener};
use crate::refresh_lock;
use crate::setup::{TestResult, test_mail};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Service {
    Google,
    Microsoft,
}

impl Service {
    fn of(config: &AccountConfig) -> Option<Self> {
        if config.kind != ConfigKind::Imap || config.auth_method() != AuthMethod::Oauth {
            return None;
        }
        match config.oauth_provider.as_deref().map(str::to_lowercase).as_deref() {
            None | Some("google") => Some(Self::Google),
            Some("microsoft" | "outlook" | "office365") => Some(Self::Microsoft),
            Some(_) => None,
        }
    }

    fn client_id(self, apps: &AppCredentials) -> Option<&str> {
        match self {
            Self::Google => nonempty(&apps.google_client_id).filter(|_| apps.google_configured()),
            Self::Microsoft => nonempty(&apps.microsoft_client_id),
        }
    }
}

/// Whether to offer the move: this build has Birdsong's own registration for the
/// account's provider, and the account signs in with neither that nor the person's own.
pub fn can_move(config: &AccountConfig, own: &AppCredentials, built_in: &AppCredentials) -> bool {
    let Some(service) = Service::of(config) else { return false };
    let (Some(current), Some(ours)) = (nonempty(&config.oauth_client_id), service.client_id(built_in)) else {
        return false;
    };
    let in_effect = own.or_built_in(built_in);
    current != ours && Some(current) != service.client_id(&in_effect)
}

/// Signs in again with the registration in effect and swaps it in. Returns the updated
/// account, already saved to `config_path`. On any error the account is untouched.
pub async fn move_account(
    account: &AccountConfig,
    apps: &AppCredentials,
    open: &UrlOpener,
    secrets: &Arc<dyn SecretStore>,
    config_path: &Path,
) -> anyhow::Result<AccountConfig> {
    let lock_dir = birdsong_core::paths::support_dir();
    let target = Target::new(account, apps)?;
    let check = |config: AccountConfig, secret: ResolvedSecret| async move {
        let Some(imap) = &config.imap else { return TestResult::default() };
        test_mail(imap, config.smtp.as_ref(), config.mailbox.as_deref().unwrap_or("INBOX"), &secret).await
    };
    target.run(account, open, secrets, config_path, &lock_dir, check).await
}

struct Target {
    provider: OAuthProvider,
    client_id: String,
    client_secret: Option<String>,
}

impl Target {
    fn new(account: &AccountConfig, apps: &AppCredentials) -> anyhow::Result<Self> {
        let service = Service::of(account).context("This account does not sign in with Google or Microsoft.")?;
        let client_id = service.client_id(apps).context("This copy of Birdsong has no sign-in of its own yet.")?.to_string();
        Ok(match service {
            Service::Google => {
                Self { provider: OAuthProvider::google(), client_id, client_secret: apps.google_client_secret.clone() }
            }
            Service::Microsoft => Self { provider: OAuthProvider::microsoft(), client_id, client_secret: None },
        })
    }

    async fn run<F, Fut>(
        self,
        account: &AccountConfig,
        open: &UrlOpener,
        secrets: &Arc<dyn SecretStore>,
        config_path: &Path,
        lock_dir: &Path,
        check: F,
    ) -> anyhow::Result<AccountConfig>
    where
        F: FnOnce(AccountConfig, ResolvedSecret) -> Fut,
        Fut: Future<Output = TestResult>,
    {
        let moved = async {
            let client = OAuthClient::new(self.provider, self.client_id.clone(), self.client_secret.clone());
            let tokens = client.authorize(Some(&account.address), open).await?;
            same_address(account, &tokens)?;
            let refresh_token = tokens.refresh_token.clone().context("The sign-in returned no refresh token.")?;
            let test = check(account.clone(), ResolvedSecret::AccessToken(tokens.access_token)).await;
            if !test.can_receive {
                anyhow::bail!("{}", test.receive_error.unwrap_or_else(|| "Could not open the mailbox.".into()));
            }
            if account.smtp.is_some() && !test.can_send {
                let why = test.send_error.unwrap_or_else(|| "no reason given".into());
                anyhow::bail!("The new sign-in can read mail but not send it ({why}).");
            }
            let grant = Grant { client_id: self.client_id, client_secret: self.client_secret, refresh_token };
            commit(account, &grant, secrets.as_ref(), config_path, lock_dir).await
        };
        moved.await.map_err(|e| anyhow::anyhow!("{e:#} \u{201c}{}\u{201d} is unchanged and keeps its current sign-in.", account.label))
    }
}

fn same_address(account: &AccountConfig, tokens: &OAuthTokens) -> anyhow::Result<()> {
    let user = account.imap.as_ref().map(|i| i.user.as_str()).unwrap_or_default();
    let matches = |a: &String| a.eq_ignore_ascii_case(account.address.trim()) || a.eq_ignore_ascii_case(user.trim());
    if tokens.addresses.iter().any(matches) {
        return Ok(());
    }
    match tokens.addresses.first() {
        Some(other) => anyhow::bail!("You signed in as {other}, but this account is {}. Try again as {0}.", account.address),
        None => anyhow::bail!("The sign-in did not say which address it is for, so Birdsong did not use it."),
    }
}

/// Writes the new token and the new id, or neither.
async fn commit(
    account: &AccountConfig,
    grant: &Grant,
    secrets: &dyn SecretStore,
    config_path: &Path,
    lock_dir: &Path,
) -> anyhow::Result<AccountConfig> {
    // A refresh that is under way would otherwise write the old token back over this one.
    let _lock = refresh_lock::acquire(lock_dir).await.context("could not lock the saved sign-in")?;
    // No await from here on: cancelling the move cannot stop it half way.
    if !config_path.exists() {
        anyhow::bail!("The account list could not be found.");
    }
    let mut file = Configuration::load(config_path).context("The account list could not be read.")?;
    let Some(entry) = file.accounts.iter_mut().find(|a| a.id == account.id && a.address == account.address) else {
        anyhow::bail!("The account was removed in the meantime.");
    };
    entry.oauth_client_id = Some(grant.client_id.clone());
    let updated = entry.clone();

    let key = secrets::key(&account.id, Purpose::OauthRefresh);
    let before = secrets.get(&key);
    secrets.set(&key, &grant.encode()?).context("The new sign-in could not be saved.")?;
    if let Err(e) = file.write(config_path) {
        // An empty secret reads as no secret.
        if let Err(undo) = secrets.set(&key, before.as_deref().unwrap_or_default()) {
            // Still consistent: the stored grant names the id it belongs to.
            tracing::error!(account = %account.id, "could not put the old sign-in back: {undo}");
        }
        return Err(e.context("The account list could not be saved."));
    }
    // Only linking a calendar reads this copy; the grant above has its own.
    if let Some(secret) = &grant.client_secret {
        let _ = secrets.set(&secrets::key(&account.id, Purpose::OauthClientSecret), secret);
    }
    Ok(updated)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::credentials::CredentialResolver;
    use crate::credentials::tests::{MemorySecrets, ReadOnlySecrets, fake_token_endpoint_logged};
    use crate::oauth::tests::{consenting_browser, id_token, refusing_browser};

    const OLD_ID: &str = "9e5f94bc-e8a4-4e73-b8be-63364c29d753";
    const KEY: &str = "outlook-1.oauth-refresh";

    fn account() -> AccountConfig {
        serde_json::from_value(serde_json::json!({
            "id": "outlook-1", "kind": "imap", "label": "School", "address": "pat@example.test", "auth": "oauth",
            "oauthProvider": "microsoft", "oauthClientID": OLD_ID,
            "imap": {"host": "imap.example.test", "user": "pat@example.test"},
            "smtp": {"host": "smtp.example.test", "user": "pat@example.test"}
        }))
        .unwrap()
    }

    struct World {
        dir: tempfile::TempDir,
        store: Arc<MemorySecrets>,
        log: Arc<parking_lot::Mutex<Vec<String>>>,
        provider: OAuthProvider,
    }

    impl World {
        async fn new(signed_in_as: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let other: AccountConfig =
                serde_json::from_str(r#"{"id":"z","kind":"demo","label":"Z","address":"z"}"#).unwrap();
            Configuration { accounts: vec![account(), other] }.write(&dir.path().join("config.json")).unwrap();
            let store = Arc::new(MemorySecrets::default());
            store.set(KEY, "old-token").unwrap();
            let claims = format!(r#"{{"preferred_username":"{signed_in_as}"}}"#);
            let body = format!(
                r#"{{"access_token":"new-access","refresh_token":"new-token","expires_in":3600,"id_token":"{}"}}"#,
                id_token(&claims)
            );
            let (provider, log) = fake_token_endpoint_logged(200, body, OAuthProvider::microsoft()).await;
            Self { dir, store, log, provider }
        }

        fn config(&self) -> PathBuf {
            self.dir.path().join("config.json")
        }

        async fn go(&self, open: UrlOpener, secrets: Arc<dyn SecretStore>, test: TestResult) -> anyhow::Result<AccountConfig> {
            let target = Target { provider: self.provider.clone(), client_id: "ours".into(), client_secret: None };
            target
                .run(&account(), &open, &secrets, &self.config(), self.dir.path(), move |_, secret| async move {
                    assert_eq!(secret, ResolvedSecret::AccessToken("new-access".into()));
                    test
                })
                .await
        }

        fn assert_untouched(&self, e: &anyhow::Error) {
            assert!(e.to_string().contains("“School” is unchanged"), "{e}");
            assert_eq!(self.store.get(KEY).as_deref(), Some("old-token"));
            let saved = Configuration::load(&self.config()).unwrap();
            assert_eq!(saved.accounts.first().unwrap().oauth_client_id.as_deref(), Some(OLD_ID));
        }
    }

    fn good() -> TestResult {
        TestResult { can_receive: true, can_send: true, ..Default::default() }
    }

    #[tokio::test]
    async fn a_move_swaps_the_id_and_token_and_refreshes_with_the_new_id() {
        let w = World::new("Pat@Example.test").await;
        let updated = w.go(consenting_browser(), w.store.clone(), good()).await.unwrap();
        assert_eq!(updated.oauth_client_id.as_deref(), Some("ours"));
        assert_eq!(updated.id, "outlook-1");

        let saved = Configuration::load(&w.config()).unwrap();
        let ids: Vec<&str> = saved.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["outlook-1", "z"], "the list keeps its order");
        assert_eq!(saved.accounts.first().unwrap().oauth_client_id.as_deref(), Some("ours"));

        // A process that still holds the old config uses the id the token belongs to.
        for config in [updated, account()] {
            let r = CredentialResolver::new(config, w.store.clone())
                .with_provider(w.provider.clone())
                .with_lock_dir(w.dir.path().to_path_buf());
            r.access_token().await.unwrap();
            let last = w.log.lock().last().unwrap().clone();
            assert!(last.contains("client_id=ours&refresh_token=new-token"), "{last}");
        }
    }

    #[tokio::test]
    async fn signing_in_as_someone_else_changes_nothing() {
        let w = World::new("sam@example.test").await;
        let e = w.go(consenting_browser(), w.store.clone(), good()).await.unwrap_err();
        assert!(e.to_string().contains("signed in as sam@example.test, but this account is pat@example.test"), "{e}");
        w.assert_untouched(&e);

        let w = World::new("not-an-address").await;
        w.assert_untouched(&w.go(consenting_browser(), w.store.clone(), good()).await.unwrap_err());
    }

    #[tokio::test]
    async fn a_refused_sign_in_changes_nothing() {
        let w = World::new("pat@example.test").await;
        let open = refusing_browser("consent_required", "AADSTS90094: Admin consent is required.");
        let e = w.go(open, w.store.clone(), good()).await.unwrap_err();
        assert!(e.to_string().contains("IT admin to approve"), "{e}");
        assert!(w.log.lock().is_empty(), "no code, so no token request");
        w.assert_untouched(&e);
    }

    #[tokio::test]
    async fn a_mailbox_that_does_not_open_changes_nothing() {
        let w = World::new("pat@example.test").await;
        let closed = TestResult { receive_error: Some("IMAP is off".into()), ..Default::default() };
        let e = w.go(consenting_browser(), w.store.clone(), closed).await.unwrap_err();
        assert!(e.to_string().contains("IMAP is off"));
        w.assert_untouched(&e);
        let mute = TestResult { can_receive: true, send_error: Some("SMTP is off".into()), ..Default::default() };
        let e = w.go(consenting_browser(), w.store.clone(), mute).await.unwrap_err();
        assert!(e.to_string().contains("SMTP is off"));
        w.assert_untouched(&e);
    }

    #[tokio::test]
    async fn a_save_that_fails_changes_nothing() {
        // The token cannot be written.
        let w = World::new("pat@example.test").await;
        let full = MemorySecrets::default();
        full.set(KEY, "old-token").unwrap();
        let e = w.go(consenting_browser(), Arc::new(ReadOnlySecrets(full)), good()).await.unwrap_err();
        w.assert_untouched(&e);

        // The token is written, then the account list cannot be: the token goes back.
        let w = World::new("pat@example.test").await;
        let grant = Grant { client_id: "ours".into(), client_secret: None, refresh_token: "new-token".into() };
        let lock = tempfile::tempdir().unwrap();
        let chflags = |flag: &str| {
            assert!(std::process::Command::new("/usr/bin/chflags").arg(flag).arg(w.config()).status().unwrap().success());
        };
        chflags("uchg");
        let e = commit(&account(), &grant, w.store.as_ref(), &w.config(), lock.path()).await;
        chflags("nouchg");
        assert!(e.unwrap_err().to_string().contains("could not be saved"));
        assert_eq!(w.store.get(KEY).as_deref(), Some("old-token"));

        // The account was removed while the browser was open.
        Configuration::default().write(&w.config()).unwrap();
        let e = commit(&account(), &grant, w.store.as_ref(), &w.config(), lock.path()).await.unwrap_err();
        assert!(e.to_string().contains("removed"));
        assert_eq!(w.store.get(KEY).as_deref(), Some("old-token"));
    }

    #[test]
    fn the_move_is_offered_only_for_another_apps_id() {
        let built_in = AppCredentials { microsoft_client_id: Some("ours".into()), ..Default::default() };
        let none = AppCredentials::default();
        let mut a = account();
        assert!(can_move(&a, &none, &built_in));
        assert!(!can_move(&a, &none, &none), "nothing to move to");

        // The other app's id was also pasted as the person's own: still another app's.
        let pasted = AppCredentials { microsoft_client_id: Some(OLD_ID.into()), ..Default::default() };
        assert!(can_move(&a, &pasted, &built_in));

        a.oauth_client_id = Some("ours".into());
        assert!(!can_move(&a, &none, &built_in));
        a.oauth_client_id = Some("mine".into());
        let own = AppCredentials { microsoft_client_id: Some("mine".into()), ..Default::default() };
        assert!(!can_move(&a, &own, &built_in));

        // No Google registration in this build, and none exists for Fastmail.
        a = account();
        a.oauth_provider = None;
        assert!(!can_move(&a, &none, &built_in));
        a.oauth_provider = Some("fastmail".into());
        assert!(!can_move(&a, &none, &built_in));
    }
}
