//! Credentials for the CLI. Token refresh, the cross-process refresh lock and
//! rotated-token handling are the mail crate's `CredentialResolver` and
//! `OAuthClient`; this adds the CLI's keychain fallback and the calendar scopes.

use std::sync::Arc;

use birdsong_core::AccountConfig;
use birdsong_core::secrets;
use birdsong_mail::oauth::{OAuthClient, OAuthProvider, OAuthTokens};
use birdsong_mail::{CredentialResolver, ResolvedAuth, SecretStore};

use crate::beeper::security_token;
use crate::error::Res;
use crate::rt::block_on;

pub use birdsong_mail::ResolvedSecret as Secret;

/// Keychain service for items saved under the app's id. Read first.
const KEYCHAIN_SERVICE: &str = "work.chang.birdsong";
/// The Swift app's service name. Read as a fallback so an old sign-in still works.
const LEGACY_KEYCHAIN_SERVICE: &str = "com.omnibox.app";

/// Calendar links ask for different scopes than the mail accounts of the same provider.
pub fn google_calendar() -> OAuthProvider {
    OAuthProvider { scope: "https://www.googleapis.com/auth/calendar.readonly openid email".into(), ..OAuthProvider::google() }
}

pub fn microsoft_calendar() -> OAuthProvider {
    OAuthProvider {
        scope: "https://graph.microsoft.com/Calendars.Read https://graph.microsoft.com/User.Read offline_access openid email".into(),
        ..OAuthProvider::microsoft()
    }
}

pub fn refresh(provider: OAuthProvider, client_id: &str, client_secret: Option<&str>, refresh_token: &str) -> Res<OAuthTokens> {
    let client = OAuthClient::new(provider, client_id, client_secret.map(str::to_string));
    Ok(block_on(client.refresh(refresh_token))??)
}

pub fn secret(key: &str) -> Option<String> {
    if let Some(v) = secrets::get(key) {
        return Some(v);
    }
    if std::env::var("BIRDSONG_NO_KEYCHAIN").is_ok_and(|v| v == "1") {
        return None;
    }
    let v = security_token(KEYCHAIN_SERVICE, key).or_else(|| security_token(LEGACY_KEYCHAIN_SERVICE, key))?;
    let _ = secrets::set(key, &v);
    Some(v)
}

/// The app's secret files first, then the login keychain (which is copied into the files).
struct CliSecrets;

impl SecretStore for CliSecrets {
    fn get(&self, key: &str) -> Option<String> {
        secret(key)
    }

    fn set(&self, key: &str, value: &str) -> std::io::Result<()> {
        secrets::set(key, value)
    }
}

pub fn imap_auth(cfg: &AccountConfig) -> Res<ResolvedAuth> {
    let resolver = CredentialResolver::new(cfg.clone(), Arc::new(CliSecrets));
    Ok(block_on(resolver.imap_auth())??)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// One-shot token endpoint; returns its provider and the request it received.
    fn token_endpoint(status: &'static str, body: &'static str) -> (OAuthProvider, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).into_owned();
                if let Some(i) = text.find("\r\n\r\n") {
                    let len: usize = text.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                    if got.len() >= i + 4 + len || n == 0 {
                        break;
                    }
                }
            }
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            s.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&got).into_owned()
        });
        let provider = OAuthProvider { token_endpoint: format!("http://127.0.0.1:{port}/token"), ..google_calendar() };
        (provider, handle)
    }

    #[test]
    fn calendar_refresh_posts_the_grant_and_keeps_the_old_refresh_token() {
        let (provider, request) = token_endpoint("200 OK", r#"{"access_token":"fresh","expires_in":3600}"#);
        let tokens = refresh(provider, "cid", Some("sec"), "old-refresh").unwrap();
        assert_eq!(tokens.access_token, "fresh");
        assert_eq!(tokens.refresh_token.as_deref(), Some("old-refresh"));
        let request = request.join().unwrap();
        assert!(request.starts_with("POST /token "));
        assert!(request.ends_with("client_id=cid&refresh_token=old-refresh&grant_type=refresh_token&client_secret=sec"));
    }

    #[test]
    fn refresh_failure_reports_the_providers_description() {
        let (provider, _) = token_endpoint("400 Bad Request", r#"{"error":"invalid_grant","error_description":"Token has been revoked."}"#);
        let err = refresh(provider, "cid", None, "r").unwrap_err();
        assert_eq!(err.0, "Token has been revoked.");
    }

    #[test]
    fn calendar_scopes_differ_from_mail_scopes() {
        assert!(google_calendar().scope.contains("calendar.readonly"));
        assert!(!OAuthProvider::google().scope.contains("calendar"));
        assert_eq!(microsoft_calendar().token_endpoint, OAuthProvider::microsoft().token_endpoint);
        assert!(microsoft_calendar().sends_scope_on_refresh);
    }
}
