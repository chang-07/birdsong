//! The sign-in flow the setup panel drives: phone number, login code, then the
//! two-step verification password if the account has one.
//!
//! The session stays in memory until sign-in succeeds; only then is it saved
//! under the new account's id.

use std::sync::Arc;

use birdsong_core::{AccountConfig, ConfigKind};
use grammers_client::SignInError;
use grammers_client::client::{LoginToken, PasswordToken};
use grammers_client::peer::User;
use tokio::sync::Mutex;

use super::keys::AppKeys;
use super::map::{clean_code, normalize_phone};
use super::net::{Running, explain};
use super::session::{FileSession, Place, secret_key};

/// What comes after the login code.
pub enum Step {
    Done(Box<SignedIn>),
    /// The account has two-step verification. `hint` is the user's own hint.
    Password { hint: Option<String> },
}

pub struct SignedIn {
    pub config: AccountConfig,
    /// The account's display name, for the status line.
    pub name: String,
}

#[derive(Default)]
struct Pending {
    phone: String,
    code: Option<LoginToken>,
    password: Option<PasswordToken>,
}

pub struct Login {
    keys: AppKeys,
    running: Running,
    pending: Mutex<Pending>,
}

impl Login {
    /// Open a connection for signing in. Must run inside a Tokio runtime.
    pub fn start(keys: AppKeys) -> Arc<Self> {
        let running = Running::start(&keys, Arc::new(FileSession::in_memory()));
        Arc::new(Self { keys, running, pending: Mutex::default() })
    }

    /// Ask Telegram to send a login code, normally to the user's other
    /// Telegram apps. Returns the phone number as it was sent.
    pub async fn request_code(&self, phone: &str) -> Result<String, String> {
        let phone = normalize_phone(phone).ok_or("Enter the phone number with its country code, such as +44 7700 900123.")?;
        let token = self.running.client.request_login_code(&phone, &self.keys.api_hash).await.map_err(|e| explain(&e))?;
        let mut p = self.pending.lock().await;
        *p = Pending { phone: phone.clone(), code: Some(token), password: None };
        Ok(phone)
    }

    pub async fn submit_code(&self, code: &str) -> Result<Step, String> {
        let code = clean_code(code);
        if code.is_empty() {
            return Err("Enter the code Telegram sent you.".into());
        }
        let mut p = self.pending.lock().await;
        let Some(token) = p.code.as_ref() else { return Err("Ask for a code first.".into()) };
        match self.running.client.sign_in(token, &code).await {
            Ok(user) => {
                let phone = p.phone.clone();
                drop(p);
                self.finish(&user, &phone).map(|s| Step::Done(Box::new(s)))
            }
            Err(SignInError::PasswordRequired(token)) => {
                let hint = token.hint().map(str::to_string).filter(|h| !h.is_empty());
                p.password = Some(token);
                Ok(Step::Password { hint })
            }
            Err(e) => Err(sign_in_error(e)),
        }
    }

    pub async fn submit_password(&self, password: &str) -> Result<SignedIn, String> {
        if password.is_empty() {
            return Err("Enter your two-step verification password.".into());
        }
        let mut p = self.pending.lock().await;
        let Some(token) = p.password.take() else { return Err("Ask for a code first.".into()) };
        match self.running.client.check_password(token, password.as_bytes()).await {
            Ok(user) => {
                let phone = p.phone.clone();
                drop(p);
                self.finish(&user, &phone)
            }
            Err(SignInError::InvalidPassword(token)) => {
                p.password = Some(token);
                Err("That password is not correct.".into())
            }
            Err(e) => Err(sign_in_error(e)),
        }
    }

    fn finish(&self, user: &User, phone: &str) -> Result<SignedIn, String> {
        let user_id = user.id().bare_id().unwrap_or_default();
        let name = user.full_name();
        let config = account_config(user_id, phone, &name);
        self.running
            .session
            .persist_to(Place::Secret(secret_key(&config.id)))
            .map_err(|e| format!("Signed in, but the session could not be saved: {e:#}"))?;
        Ok(SignedIn { config, name })
    }
}

fn sign_in_error(e: SignInError) -> String {
    match e {
        SignInError::SignUpRequired => {
            "This phone number has no Telegram account. Create one in the Telegram app first.".into()
        }
        SignInError::InvalidCode => "That code is not correct.".into(),
        SignInError::PasswordRequired(_) | SignInError::InvalidPassword(_) => "That password is not correct.".into(),
        SignInError::Other(e) => explain(&e),
    }
}

/// The account entry for a signed-in Telegram user.
pub fn account_config(user_id: i64, phone: &str, name: &str) -> AccountConfig {
    let address = if phone.is_empty() { user_id.to_string() } else { phone.to_string() };
    AccountConfig {
        id: AccountConfig::make_id("telegram", &user_id.to_string()),
        kind: ConfigKind::Telegram,
        label: "Telegram".into(),
        color: None,
        address,
        display_name: Some(name.to_string()).filter(|n| !n.trim().is_empty()),
        auth: None,
        imap: None,
        smtp: None,
        mailbox: None,
        backfill: None,
        oauth_client_id: None,
        oauth_provider: None,
        homeserver: None,
        presents_as: None,
        live_interval: None,
        space: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_config_for_a_user() {
        let c = account_config(12345, "+15550100", "Ada Lovelace");
        assert_eq!(c.id, "telegram-12345");
        assert_eq!(c.kind, ConfigKind::Telegram);
        assert_eq!(c.address, "+15550100");
        assert_eq!(c.display_name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(c.account_kind(), birdsong_core::AccountKind::Matrix);
        assert_eq!(account_config(9, "", " ").address, "9");
        assert_eq!(account_config(9, "", " ").display_name, None);
    }
}
