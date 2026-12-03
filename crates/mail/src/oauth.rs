use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct OAuthError(pub String, pub bool);

impl OAuthError {
    fn new(msg: impl Into<String>) -> Self {
        Self(msg.into(), false)
    }

    /// True when the provider said the refresh token is dead (`invalid_grant`):
    /// retrying with the same token can never work; the user has to reconnect.
    pub fn is_invalid_grant(&self) -> bool {
        self.1
    }
}

fn oerr<T>(msg: impl Into<String>) -> Result<T, OAuthError> {
    Err(OAuthError(msg.into(), false))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthProvider {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub scope: String,
    pub sends_scope_on_refresh: bool,
}

impl OAuthProvider {
    pub fn named(name: Option<&str>) -> Self {
        match name.map(str::to_lowercase).as_deref() {
            Some("microsoft" | "outlook" | "office365") => Self::microsoft(),
            Some("fastmail") => Self::fastmail(),
            _ => Self::google(),
        }
    }

    pub fn google() -> Self {
        Self {
            authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_endpoint: "https://oauth2.googleapis.com/token".into(),
            scope: "https://mail.google.com/ openid email".into(),
            sends_scope_on_refresh: false,
        }
    }

    pub fn microsoft() -> Self {
        Self {
            authorization_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
            token_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
            scope: "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access"
                .into(),
            sends_scope_on_refresh: true,
        }
    }

    pub fn fastmail() -> Self {
        Self {
            authorization_endpoint: "https://api.fastmail.com/oauth/authorize".into(),
            token_endpoint: "https://api.fastmail.com/oauth/refresh".into(),
            scope: "https://www.fastmail.com/dev/protocol-imap https://www.fastmail.com/dev/protocol-smtp".into(),
            sends_scope_on_refresh: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub email: Option<String>,
}

impl OAuthTokens {
    pub fn is_expired(&self) -> bool {
        chrono::Utc::now() + chrono::Duration::seconds(60) >= self.expires_at
    }
}

/// Opens the authorization URL for the user. The app passes one that launches
/// the system browser; tests pass one that drives the redirect themselves.
pub type UrlOpener = Arc<dyn Fn(&str) -> anyhow::Result<()> + Send + Sync>;

pub struct OAuthClient {
    provider: OAuthProvider,
    client_id: String,
    client_secret: Option<String>,
    http: reqwest::Client,
    pub redirect_timeout: Duration,
}

impl OAuthClient {
    pub fn new(provider: OAuthProvider, client_id: impl Into<String>, client_secret: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            provider,
            client_id: client_id.into(),
            client_secret,
            http,
            redirect_timeout: Duration::from_secs(300),
        }
    }

    pub async fn authorize(&self, login_hint: Option<&str>, open: &UrlOpener) -> Result<OAuthTokens, OAuthError> {
        let verifier = random_url_safe(64);
        let challenge = code_challenge(&verifier);
        let state = random_url_safe(32);
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| OAuthError::new(format!("could not open the sign-in listener: {e}")))?;
        let port = listener.local_addr().map_err(|e| OAuthError::new(format!("listener has no port: {e}")))?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}");

        let mut url = url::Url::parse(&self.provider.authorization_endpoint)
            .map_err(|_| OAuthError::new("could not build the authorization URL"))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("client_id", &self.client_id)
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("response_type", "code")
                .append_pair("scope", &self.provider.scope)
                .append_pair("state", &state)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("access_type", "offline")
                .append_pair("prompt", "consent");
            if let Some(hint) = login_hint {
                q.append_pair("login_hint", hint);
            }
        }
        open(url.as_str()).map_err(|e| OAuthError::new(format!("could not open the browser: {e:#}")))?;

        let code = tokio::time::timeout(self.redirect_timeout, await_code(listener, &state))
            .await
            .map_err(|_| OAuthError::new("timed out waiting for the browser redirect"))??;
        self.exchange(&code, &verifier, &redirect_uri).await
    }

    async fn exchange(&self, code: &str, verifier: &str, redirect_uri: &str) -> Result<OAuthTokens, OAuthError> {
        let mut fields = vec![
            ("client_id", self.client_id.as_str()),
            ("code", code),
            ("code_verifier", verifier),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect_uri),
        ];
        if let Some(s) = &self.client_secret {
            fields.push(("client_secret", s));
        }
        self.post(&fields).await
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<OAuthTokens, OAuthError> {
        let mut fields =
            vec![("client_id", self.client_id.as_str()), ("refresh_token", refresh_token), ("grant_type", "refresh_token")];
        if let Some(s) = &self.client_secret {
            fields.push(("client_secret", s));
        }
        if self.provider.sends_scope_on_refresh {
            fields.push(("scope", &self.provider.scope));
        }
        let mut tokens = self.post(&fields).await?;
        if tokens.refresh_token.is_none() {
            tokens.refresh_token = Some(refresh_token.to_string());
        }
        Ok(tokens)
    }

    async fn post(&self, fields: &[(&str, &str)]) -> Result<OAuthTokens, OAuthError> {
        let body = fields.iter().map(|(k, v)| format!("{k}={}", form_encode(v))).collect::<Vec<_>>().join("&");
        let resp = self
            .http
            .post(&self.provider.token_endpoint)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| OAuthError::new(format!("token request failed: {e}")))?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| OAuthError::new(format!("token request failed: {e}")))?;
        parse_token_response(status.is_success(), &bytes)
    }
}

pub fn parse_token_response(success: bool, body: &[u8]) -> Result<OAuthTokens, OAuthError> {
    let json: serde_json::Value = serde_json::from_slice(body).unwrap_or(serde_json::Value::Null);
    let s = |k: &str| json.get(k).and_then(|v| v.as_str()).map(String::from);
    if !success {
        let invalid_grant = s("error").as_deref() == Some("invalid_grant");
        let msg = s("error_description").or_else(|| s("error")).unwrap_or_else(|| "token request failed".into());
        return Err(OAuthError(msg, invalid_grant));
    }
    let Some(access_token) = s("access_token") else { return oerr("token response contained no access token") };
    let lifetime = json
        .get("expires_in")
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .filter(|v| v.is_finite())
        .unwrap_or(3600.0)
        .clamp(0.0, 10.0 * 365.0 * 86400.0);
    Ok(OAuthTokens {
        access_token,
        refresh_token: s("refresh_token"),
        expires_at: chrono::Utc::now() + chrono::Duration::milliseconds((lifetime * 1000.0) as i64),
        email: s("id_token").and_then(|t| email_from_id_token(&t)),
    })
}

pub fn email_from_id_token(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let trimmed = payload.trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD.decode(trimmed).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    json.get("email")?.as_str().map(String::from)
}

pub fn random_url_safe(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn xoauth2_initial_response(user: &str, access_token: &str) -> String {
    STANDARD.encode(format!("user={user}\u{1}auth=Bearer {access_token}\u{1}\u{1}"))
}

enum Redirect {
    Ignore,
    /// A request to the loopback port whose `state` is not ours. Answered with an
    /// error page, but the flow keeps waiting for the real redirect.
    Reject,
    Done(Result<String, OAuthError>),
}

async fn await_code(listener: TcpListener, expected_state: &str) -> Result<String, OAuthError> {
    loop {
        let (mut sock, _) = listener.accept().await.map_err(|e| OAuthError::new(format!("sign-in listener failed: {e}")))?;
        let mut buf = vec![0u8; 8192];
        let n = match tokio::time::timeout(Duration::from_secs(10), sock.read(&mut buf)).await {
            Ok(Ok(n)) => n,
            _ => continue,
        };
        let request = String::from_utf8_lossy(buf.get(..n).unwrap_or_default()).into_owned();
        let outcome = parse_request(&request, expected_state);
        let body = match &outcome {
            Redirect::Ignore => {
                let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                continue;
            }
            Redirect::Reject => {
                "<html><body style=\"font-family:-apple-system;padding:3rem;text-align:center\">\
                 <h2>Authorization failed</h2><p>This sign-in request did not start in Birdsong.</p></body></html>"
                    .to_string()
            }
            Redirect::Done(Ok(_)) => {
                "<html><body style=\"font-family:-apple-system;padding:3rem;text-align:center\">\
                 <h2>Birdsong is connected</h2><p>You can close this tab.</p></body></html>"
                    .to_string()
            }
            Redirect::Done(Err(e)) => format!(
                "<html><body style=\"font-family:-apple-system;padding:3rem;text-align:center\">\
                 <h2>Authorization failed</h2><p>{}</p></body></html>",
                html_escape(&e.0)
            ),
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(response.as_bytes()).await;
        let _ = sock.shutdown().await;
        if let Redirect::Done(r) = outcome {
            return r;
        }
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn parse_request(request: &str, expected_state: &str) -> Redirect {
    let Some(path) = request.lines().next().and_then(|l| l.split(' ').nth(1)) else {
        return Redirect::Done(oerr("could not read the redirect request"));
    };
    let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{path}")) else {
        return Redirect::Done(oerr("could not read the redirect request"));
    };
    if url.path() != "/" {
        return Redirect::Ignore;
    }
    let get = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    if get("state").as_deref() != Some(expected_state) {
        return Redirect::Reject;
    }
    if let Some(e) = get("error") {
        return Redirect::Done(oerr(format!("the authorization was declined ({e})")));
    }
    match get("code") {
        Some(c) if !c.is_empty() => Redirect::Done(Ok(c)),
        _ => Redirect::Done(oerr("the redirect contained no authorization code")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn xoauth2_payload() {
        let decoded = STANDARD.decode(xoauth2_initial_response("a@example.test", "tok")).unwrap();
        assert_eq!(decoded, b"user=a@example.test\x01auth=Bearer tok\x01\x01");
    }

    #[test]
    fn id_token_email() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"email":"user@example.test"}"#);
        assert_eq!(email_from_id_token(&format!("h.{payload}.s")).as_deref(), Some("user@example.test"));
        assert_eq!(email_from_id_token("garbage"), None);
        assert_eq!(email_from_id_token("a.!!!.b"), None);
    }

    #[test]
    fn pkce_challenge_is_base64url_sha256() {
        assert_eq!(code_challenge("dBjftJeZ4CVP-mJ92K9yfdYsJ1v7hVwKFEy5whSnTRk"), "zXnMUGH7kASGIPUVfVGKRJRuktCqhQSU_LAGKCHoZgY");
        assert_eq!(random_url_safe(64).len(), 86);
    }

    #[test]
    fn token_response() {
        let t = parse_token_response(true, br#"{"access_token":"a","expires_in":3599,"refresh_token":"r"}"#).unwrap();
        assert_eq!(t.access_token, "a");
        assert!(!t.is_expired());
        let e = parse_token_response(false, br#"{"error":"invalid_grant","error_description":"Bad"}"#).unwrap_err();
        assert_eq!(e.0, "Bad");
        assert!(parse_token_response(true, b"not json").is_err());
        let t = parse_token_response(true, br#"{"access_token":"a","expires_in":1e300}"#).unwrap();
        assert!(!t.is_expired());
    }

    #[test]
    fn redirect_parsing() {
        let p = |r: &str| parse_request(r, "st");
        assert!(matches!(p("GET /?code=abc&state=st&scope=x HTTP/1.1\r\n"), Redirect::Done(Ok(c)) if c == "abc"));
        assert!(matches!(p("GET /favicon.ico HTTP/1.1\r\n"), Redirect::Ignore));
        assert!(matches!(p("GET /?error=access_denied&state=st HTTP/1.1\r\n"), Redirect::Done(Err(_))));
        assert!(matches!(p(""), Redirect::Done(Err(_))));
    }

    #[test]
    fn redirect_with_wrong_or_missing_state_is_rejected() {
        let p = |r: &str| parse_request(r, "st");
        assert!(matches!(p("GET /?code=abc&state=evil HTTP/1.1\r\n"), Redirect::Reject));
        assert!(matches!(p("GET /?code=abc HTTP/1.1\r\n"), Redirect::Reject));
        assert!(matches!(p("GET /?error=access_denied HTTP/1.1\r\n"), Redirect::Reject));
    }

    #[test]
    fn invalid_grant_is_flagged() {
        let e = parse_token_response(false, br#"{"error":"invalid_grant","error_description":"Token revoked"}"#).unwrap_err();
        assert!(e.is_invalid_grant());
        let e = parse_token_response(false, br#"{"error":"temporarily_unavailable"}"#).unwrap_err();
        assert!(!e.is_invalid_grant());
    }

    #[tokio::test]
    async fn loopback_flow_with_fake_token_endpoint() {
        let token_server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let token_port = token_server.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = token_server.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let mut got = Vec::new();
            loop {
                let n = s.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(i) = text.find("\r\n\r\n") {
                    let len: usize = text
                        .lines()
                        .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                        .unwrap_or(0);
                    if got.len() >= i + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let payload = URL_SAFE_NO_PAD.encode(br#"{"email":"new@example.test"}"#);
            let body = format!(r#"{{"access_token":"at","refresh_token":"rt","expires_in":3600,"id_token":"x.{payload}.y"}}"#);
            let resp =
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            s.write_all(resp.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&got).to_string()
        });

        let provider = OAuthProvider {
            authorization_endpoint: "https://auth.example.test/authorize".into(),
            token_endpoint: format!("http://127.0.0.1:{token_port}/token"),
            scope: "mail".into(),
            sends_scope_on_refresh: false,
        };
        let client = OAuthClient::new(provider, "client-1", Some("sec ret".into()));
        let opener: UrlOpener = Arc::new(|u: &str| {
            let url = url::Url::parse(u)?;
            let redirect = url.query_pairs().find(|(k, _)| k == "redirect_uri").map(|(_, v)| v.into_owned()).unwrap();
            assert!(url.query_pairs().any(|(k, v)| k == "code_challenge_method" && v == "S256"));
            let state = url.query_pairs().find(|(k, _)| k == "state").map(|(_, v)| v.into_owned()).unwrap();
            assert!(state.len() >= 32);
            tokio::spawn(async move {
                let addr = redirect.trim_start_matches("http://").to_string();
                let mut s = tokio::net::TcpStream::connect(&addr).await.unwrap();
                s.write_all(b"GET /favicon.ico HTTP/1.1\r\n\r\n").await.unwrap();
                let mut s = tokio::net::TcpStream::connect(&addr).await.unwrap();
                s.write_all(b"GET /?code=forged&state=wrong HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
                let mut forged = String::new();
                let _ = s.read_to_string(&mut forged).await;
                assert!(forged.contains("did not start in Birdsong"));
                let mut s = tokio::net::TcpStream::connect(&addr).await.unwrap();
                s.write_all(format!("GET /?code=the-code&state={state} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).await.unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out).await;
                assert!(out.contains("Birdsong is connected"));
            });
            Ok(())
        });
        let tokens = client.authorize(Some("hint@example.test"), &opener).await.unwrap();
        assert_eq!(tokens.access_token, "at");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rt"));
        assert_eq!(tokens.email.as_deref(), Some("new@example.test"));
        let request = server.await.unwrap();
        assert!(request.contains("code=the-code"));
        assert!(!request.contains("forged"));
        assert!(request.contains("client_secret=sec%20ret"));
        assert!(request.contains("grant_type=authorization_code"));
    }
}
