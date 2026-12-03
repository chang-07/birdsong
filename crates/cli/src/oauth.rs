use std::time::Duration;

use birdsong_core::AccountConfig;
use birdsong_core::config::AuthMethod;
use birdsong_core::secrets::{self, Purpose};
use serde_json::Value;

use crate::beeper::security_token;
use crate::error::{CliError, Res};
use crate::http;

pub struct Provider {
    pub token_endpoint: &'static str,
    pub scope: &'static str,
    pub sends_scope_on_refresh: bool,
}

pub const MICROSOFT: Provider = Provider {
    token_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
    scope: "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access",
    sends_scope_on_refresh: true,
};
pub const FASTMAIL: Provider = Provider {
    token_endpoint: "https://api.fastmail.com/oauth/refresh",
    scope: "https://www.fastmail.com/dev/protocol-imap https://www.fastmail.com/dev/protocol-smtp",
    sends_scope_on_refresh: false,
};
pub const GOOGLE: Provider = Provider {
    token_endpoint: "https://oauth2.googleapis.com/token",
    scope: "https://mail.google.com/ openid email",
    sends_scope_on_refresh: false,
};
pub const GOOGLE_CALENDAR: Provider = Provider {
    token_endpoint: "https://oauth2.googleapis.com/token",
    scope: "https://www.googleapis.com/auth/calendar.readonly openid email",
    sends_scope_on_refresh: false,
};
pub const MICROSOFT_CALENDAR: Provider = Provider {
    token_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
    scope: "https://graph.microsoft.com/Calendars.Read https://graph.microsoft.com/User.Read offline_access openid email",
    sends_scope_on_refresh: true,
};

pub fn named(name: Option<&str>) -> &'static Provider {
    match name.map(str::to_lowercase).as_deref() {
        Some("microsoft" | "outlook" | "office365") => &MICROSOFT,
        Some("fastmail") => &FASTMAIL,
        _ => &GOOGLE,
    }
}

pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
}

pub fn refresh(provider: &Provider, client_id: &str, client_secret: Option<&str>, refresh_token: &str) -> Res<Tokens> {
    let mut fields = vec![("client_id", client_id), ("refresh_token", refresh_token), ("grant_type", "refresh_token")];
    if let Some(s) = client_secret {
        fields.push(("client_secret", s));
    }
    if provider.sends_scope_on_refresh {
        fields.push(("scope", provider.scope));
    }
    let body: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={}", http::form_encode(v))).collect();
    let resp = http::request(
        "POST",
        provider.token_endpoint,
        &[("Content-Type", "application/x-www-form-urlencoded")],
        Some(body.join("&").as_bytes()),
        Duration::from_secs(60),
    )?;
    let json: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    if !(200..300).contains(&resp.status) {
        let detail = json
            .get("error_description")
            .and_then(Value::as_str)
            .or_else(|| json.get("error").and_then(Value::as_str))
            .unwrap_or("token request failed");
        return Err(CliError::new(detail));
    }
    let access = json
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| CliError::new("token response contained no access token"))?;
    Ok(Tokens {
        access_token: access.to_string(),
        refresh_token: json.get("refresh_token").and_then(Value::as_str).map(str::to_string).or_else(|| Some(refresh_token.to_string())),
    })
}

pub fn secret(key: &str) -> Option<String> {
    if let Some(v) = secrets::get(key) {
        return Some(v);
    }
    if std::env::var("BIRDSONG_NO_KEYCHAIN").is_ok_and(|v| v == "1") {
        return None;
    }
    let v = security_token("com.omnibox.app", key)?;
    let _ = secrets::set(key, &v);
    Some(v)
}

pub enum Secret {
    Password(String),
    AccessToken(String),
}

pub struct Auth {
    pub username: String,
    pub secret: Secret,
}

pub fn imap_auth(cfg: &AccountConfig) -> Res<Auth> {
    let imap = cfg.imap.as_ref().ok_or_else(|| CliError(format!("account \"{}\" has no IMAP settings", cfg.label)))?;
    match cfg.auth_method() {
        AuthMethod::Password => {
            if let Some(p) = imap.password.as_ref().filter(|p| !p.is_empty()) {
                return Ok(Auth { username: imap.user.clone(), secret: Secret::Password(p.clone()) });
            }
            let stored = secret(&secrets::key(&cfg.id, Purpose::Imap))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CliError(format!("no password saved for \"{}\" — open Accounts and sign in again", cfg.label)))?;
            Ok(Auth { username: imap.user.clone(), secret: Secret::Password(stored) })
        }
        AuthMethod::Oauth => {
            let client_id = cfg
                .oauth_client_id
                .as_deref()
                .ok_or_else(|| CliError(format!("account \"{}\" has no OAuth client id", cfg.label)))?;
            let refresh_key = secrets::key(&cfg.id, Purpose::OauthRefresh);
            // Same lock the app takes: Microsoft and Fastmail rotate refresh tokens, so two
            // processes refreshing with the same one would make the second fail. Read the
            // token only once the lock is held.
            let _lock = birdsong_mail::refresh_lock::acquire_blocking(&birdsong_core::paths::support_dir()).ok();
            let rt = secret(&refresh_key)
                .ok_or_else(|| CliError(format!("\"{}\" is not signed in — open Accounts and reconnect", cfg.label)))?;
            let cs = secret(&secrets::key(&cfg.id, Purpose::OauthClientSecret));
            let tokens = refresh(named(cfg.oauth_provider.as_deref()), client_id, cs.as_deref(), &rt)?;
            if let Some(rotated) = tokens.refresh_token.as_ref().filter(|r| **r != rt)
                && let Err(e) = secrets::set(&refresh_key, rotated)
            {
                return Err(CliError(format!(
                    "could not save the renewed sign-in for \"{}\" ({e}) — open Accounts and reconnect",
                    cfg.label
                )));
            }
            Ok(Auth { username: imap.user.clone(), secret: Secret::AccessToken(tokens.access_token) })
        }
    }
}
