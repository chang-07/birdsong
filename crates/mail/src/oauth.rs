use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Other,
    /// The provider said the refresh token is dead (`invalid_grant`).
    InvalidGrant,
    /// A school or company has to approve Birdsong before its people can sign in.
    NeedsAdmin,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct OAuthError(pub String, pub Failure);

impl OAuthError {
    fn new(msg: impl Into<String>) -> Self {
        Self(msg.into(), Failure::Other)
    }

    /// Retrying with the same token can never work; the user has to reconnect.
    pub fn is_invalid_grant(&self) -> bool {
        self.1 == Failure::InvalidGrant
    }

    pub fn needs_admin(&self) -> bool {
        self.1 == Failure::NeedsAdmin
    }

    /// Turns an OAuth `error` / `error_description` pair into something to show.
    fn from_provider(error: &str, description: Option<&str>) -> Self {
        let description = description.map(tidy_description).filter(|d| !d.is_empty());
        if let Some(code) = admin_code(error, description.as_deref().unwrap_or_default()) {
            return Self(
                format!(
                    "Your school or company has to approve Birdsong before you can sign in. \
                     Ask its IT admin to approve the app \u{201c}Birdsong\u{201d} for mail, then try again. ({code})"
                ),
                Failure::NeedsAdmin,
            );
        }
        let failure = if error == "invalid_grant" { Failure::InvalidGrant } else { Failure::Other };
        Self(description.unwrap_or_else(|| error.to_string()), failure)
    }
}

/// Entra codes that mean "an administrator has to act", from
/// <https://learn.microsoft.com/en-us/entra/identity-platform/reference-error-codes>.
const ADMIN_CODES: [&str; 6] = [
    "AADSTS65001", // nobody has consented for this app
    "AADSTS90094", // administrator consent is required
    "AADSTS90095", // ... and the tenant has a request-approval page
    "AADSTS90099", // the app is not authorized in the tenant
    "AADSTS50105", // the user is not assigned to the app
    "AADSTS53003", // blocked by Conditional Access
];

fn admin_code<'a>(error: &'a str, description: &'a str) -> Option<&'a str> {
    // Google Workspace: the admin restricted the Gmail scope.
    if error == "admin_policy_enforced" {
        return Some(error);
    }
    // Whole codes only: AADSTS650012 is not AADSTS65001.
    description.split(|c: char| !c.is_ascii_alphanumeric()).find(|word| ADMIN_CODES.contains(word))
}

/// Entra appends trace ids and a timestamp after the sentence that matters.
fn tidy_description(text: &str) -> String {
    let end = ["Trace ID:", "\r", "\n"].iter().filter_map(|m| text.find(m)).min().unwrap_or(text.len());
    text.get(..end).unwrap_or(text).trim().to_string()
}

fn oerr<T>(msg: impl Into<String>) -> Result<T, OAuthError> {
    Err(OAuthError::new(msg))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthProvider {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub scope: String,
    pub sends_scope_on_refresh: bool,
    /// Host of the loopback redirect. Entra only accepts `localhost` from its
    /// portal form; Google asks for the literal address.
    pub redirect_host: &'static str,
    /// The authorize request's `prompt`.
    pub prompt: &'static str,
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
            redirect_host: "127.0.0.1",
            // Google only returns a refresh token every time when consent is shown.
            prompt: "consent",
        }
    }

    pub fn microsoft() -> Self {
        Self {
            authorization_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
            token_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
            // openid, email and profile say who signed in.
            scope: "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access openid email profile"
                .into(),
            sends_scope_on_refresh: true,
            redirect_host: "localhost",
            // Not "consent": where users may not consent themselves, that asks for an
            // admin again even after the admin has approved the app.
            prompt: "select_account",
        }
    }

    pub fn fastmail() -> Self {
        Self {
            authorization_endpoint: "https://api.fastmail.com/oauth/authorize".into(),
            token_endpoint: "https://api.fastmail.com/oauth/refresh".into(),
            scope: "https://www.fastmail.com/dev/protocol-imap https://www.fastmail.com/dev/protocol-smtp".into(),
            sends_scope_on_refresh: false,
            redirect_host: "127.0.0.1",
            prompt: "consent",
        }
    }

    /// The scope for a refresh. The identity scopes are left out: they only matter at
    /// sign-in, and tokens from before Birdsong asked for them were not granted them.
    fn refresh_scope(&self) -> String {
        let identity = |s: &&str| !matches!(*s, "openid" | "email" | "profile");
        self.scope.split(' ').filter(identity).collect::<Vec<_>>().join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub email: Option<String>,
    /// Every address the provider gave for who signed in: for a Microsoft work
    /// account the mail address and the sign-in name can differ.
    pub addresses: Vec<String>,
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
        let host = self.provider.redirect_host;
        let (listeners, port) =
            bind_loopback(host).await.map_err(|e| OAuthError::new(format!("could not open the sign-in listener: {e}")))?;
        let redirect_uri = format!("http://{host}:{port}");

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
                .append_pair("prompt", self.provider.prompt);
            if let Some(hint) = login_hint {
                q.append_pair("login_hint", hint);
            }
        }
        open(url.as_str()).map_err(|e| OAuthError::new(format!("could not open the browser: {e:#}")))?;

        let code = tokio::time::timeout(self.redirect_timeout, await_code(listeners, &state))
            .await
            .map_err(|_| {
                OAuthError::new(
                    "Timed out waiting for the browser. If the page said an admin has to approve Birdsong, \
                     ask your school's or company's IT admin to approve it, then try again.",
                )
            })??;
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
        let scope = self.provider.refresh_scope();
        if self.provider.sends_scope_on_refresh {
            fields.push(("scope", &scope));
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
        let error = s("error").unwrap_or_else(|| "token request failed".into());
        return Err(OAuthError::from_provider(&error, s("error_description").as_deref()));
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
        addresses: s("id_token").map(|t| addresses_from_id_token(&t)).unwrap_or_default(),
    })
}

fn id_token_claims(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn email_from_id_token(token: &str) -> Option<String> {
    id_token_claims(token)?.get("email")?.as_str().map(String::from)
}

fn addresses_from_id_token(token: &str) -> Vec<String> {
    let Some(claims) = id_token_claims(token) else { return Vec::new() };
    let mut found: Vec<String> = Vec::new();
    for name in ["email", "preferred_username", "upn"] {
        if let Some(a) = claims.get(name).and_then(|v| v.as_str()).filter(|a| a.contains('@'))
            && !found.iter().any(|f| f.eq_ignore_ascii_case(a))
        {
            found.push(a.to_string());
        }
    }
    found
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

/// Listens on a free loopback port. `localhost` can mean either address family,
/// so for it the same port is taken on both; another program holding the IPv6 side
/// would otherwise receive the redirect.
async fn bind_loopback(host: &str) -> std::io::Result<(Vec<TcpListener>, u16)> {
    let mut attempts = 0;
    loop {
        attempts += 1;
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = v4.local_addr()?.port();
        if host != "localhost" {
            return Ok((vec![v4], port));
        }
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            Ok(v6) => return Ok((vec![v4, v6], port)),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && attempts < 10 => {}
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Err(e),
            // This Mac has no IPv6 loopback, so nothing else can listen there either.
            Err(_) => return Ok((vec![v4], port)),
        }
    }
}

/// Waits for the redirect that carries our `state`. Each connection is served on its
/// own task: browsers open spare connections that never send anything.
async fn await_code(listeners: Vec<TcpListener>, expected_state: &str) -> Result<String, OAuthError> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut accepting = tokio::task::JoinSet::new();
    for listener in listeners {
        let (tx, state) = (tx.clone(), expected_state.to_string());
        accepting.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((sock, _)) => {
                        let (tx, state) = (tx.clone(), state.clone());
                        tokio::spawn(async move {
                            if let Some(outcome) = serve_redirect(sock, &state).await {
                                let _ = tx.send(outcome);
                            }
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(oerr(format!("sign-in listener failed: {e}")));
                        return;
                    }
                }
            }
        });
    }
    rx.recv().await.unwrap_or_else(|| oerr("sign-in listener stopped"))
}

const MAX_REQUEST: usize = 64 * 1024;

async fn read_request(sock: &mut TcpStream) -> String {
    let mut got = Vec::new();
    let mut buf = [0u8; 8192];
    let read = async {
        while let Ok(n) = sock.read(&mut buf).await {
            got.extend_from_slice(buf.get(..n).unwrap_or_default());
            if n == 0 || got.len() > MAX_REQUEST || got.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(10), read).await;
    String::from_utf8_lossy(&got).into_owned()
}

/// Answers one connection. `Some` ends the sign-in.
async fn serve_redirect(mut sock: TcpStream, expected_state: &str) -> Option<Result<String, OAuthError>> {
    let request = read_request(&mut sock).await;
    let outcome = parse_request(&request, expected_state);
    let (title, text) = match &outcome {
        Redirect::Ignore => {
            let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            return None;
        }
        Redirect::Reject => ("Authorization failed", "This sign-in request did not start in Birdsong.".to_string()),
        Redirect::Done(Ok(_)) => ("Back to Birdsong", "Birdsong is finishing the sign-in. You can close this tab.".to_string()),
        Redirect::Done(Err(e)) => ("Authorization failed", html_escape(&e.0)),
    };
    let body = format!(
        "<html><body style=\"font-family:-apple-system;padding:3rem;text-align:center\">\
         <h2>{title}</h2><p>{text}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(response.as_bytes()).await;
    let _ = sock.shutdown().await;
    match outcome {
        Redirect::Done(r) => Some(r),
        Redirect::Ignore | Redirect::Reject => None,
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn parse_request(request: &str, expected_state: &str) -> Redirect {
    let Some(path) = request.lines().next().and_then(|l| l.split(' ').nth(1)) else {
        return Redirect::Ignore;
    };
    let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{path}")) else {
        return Redirect::Ignore;
    };
    if url.path() != "/" {
        return Redirect::Ignore;
    }
    let get = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    if get("state").as_deref() != Some(expected_state) {
        return Redirect::Reject;
    }
    if let Some(e) = get("error") {
        return Redirect::Done(Err(declined(&e, get("error_description").as_deref())));
    }
    match get("code") {
        Some(c) if !c.is_empty() => Redirect::Done(Ok(c)),
        _ => Redirect::Done(oerr("the redirect contained no authorization code")),
    }
}

fn declined(error: &str, description: Option<&str>) -> OAuthError {
    let e = OAuthError::from_provider(error, description);
    if e.needs_admin() {
        return e;
    }
    if error == "access_denied" {
        // Entra also sends this when someone leaves its "Need admin approval" page.
        return OAuthError::new(
            "The sign-in was cancelled. If the page said an admin has to approve Birdsong, \
             ask your school's or company's IT admin to approve it, then try again.",
        );
    }
    OAuthError::new(format!("The sign-in was refused: {} ({error})", e.0))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
pub(crate) mod tests {
    use super::*;

    pub fn id_token(claims: &str) -> String {
        format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims))
    }

    /// A browser in which the person agrees.
    pub fn consenting_browser() -> UrlOpener {
        browser("code=the-code".into())
    }

    /// A browser in which the provider sends back an error.
    pub fn refusing_browser(error: &str, description: &str) -> UrlOpener {
        browser(format!("error={error}&error_description={}", form_encode(description)))
    }

    fn browser(answer: String) -> UrlOpener {
        Arc::new(move |u: &str| {
            let url = url::Url::parse(u)?;
            let get = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).unwrap();
            let addr = get("redirect_uri").trim_start_matches("http://").to_string();
            let request = format!("GET /?{answer}&state={} HTTP/1.1\r\nHost: x\r\n\r\n", get("state"));
            tokio::spawn(async move {
                let mut s = TcpStream::connect(&addr).await.unwrap();
                s.write_all(request.as_bytes()).await.unwrap();
                let _ = s.read_to_string(&mut String::new()).await;
            });
            Ok(())
        })
    }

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
        assert!(matches!(p(""), Redirect::Ignore), "a spare browser connection must not end the sign-in");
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
            ..OAuthProvider::microsoft()
        };
        let client = OAuthClient::new(provider, "client-1", Some("sec ret".into()));
        let challenge = Arc::new(parking_lot::Mutex::new(String::new()));
        let seen = challenge.clone();
        let opener: UrlOpener = Arc::new(move |u: &str| {
            let url = url::Url::parse(u)?;
            let challenge = url.query_pairs().find(|(k, _)| k == "code_challenge").map(|(_, v)| v.into_owned()).unwrap();
            *seen.lock() = challenge;
            let redirect = url.query_pairs().find(|(k, _)| k == "redirect_uri").map(|(_, v)| v.into_owned()).unwrap();
            assert!(url.query_pairs().any(|(k, v)| k == "code_challenge_method" && v == "S256"));
            let state = url.query_pairs().find(|(k, _)| k == "state").map(|(_, v)| v.into_owned()).unwrap();
            assert!(state.len() >= 32);
            tokio::spawn(async move {
                let addr = redirect.trim_start_matches("http://").to_string();
                assert!(addr.starts_with("localhost:"), "{addr}");
                // A spare connection that stays silent must not hold up the real one.
                let _idle = tokio::net::TcpStream::connect(&addr).await.unwrap();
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
                assert!(out.contains("You can close this tab"));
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
        // The verifier sent to the token endpoint is the one behind the challenge.
        let verifier = request.split("code_verifier=").nth(1).unwrap().split('&').next().unwrap();
        assert!((43..=128).contains(&verifier.len()));
        assert_eq!(code_challenge(verifier), *challenge.lock());
        assert!(request.contains("redirect_uri=http%3A%2F%2Flocalhost%3A"));
    }

    #[tokio::test]
    async fn localhost_is_held_on_both_address_families() {
        let (listeners, port) = bind_loopback("localhost").await.unwrap();
        if listeners.len() == 2 {
            assert!(TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await.is_err());
        }
        assert_eq!(bind_loopback("127.0.0.1").await.unwrap().0.len(), 1);
    }

    #[test]
    fn admin_approval_is_explained() {
        for (error, text) in [
            ("consent_required", "AADSTS65001: The user or administrator has not consented.\r\nTrace ID: x"),
            ("access_denied", "AADSTS90094: Admin consent is required. Trace ID: x"),
            ("interaction_required", "AADSTS90095: ask your admin"),
            ("admin_policy_enforced", ""),
        ] {
            let e = declined(error, Some(text));
            assert!(e.needs_admin(), "{error} {text}");
            assert!(e.0.contains("IT admin to approve") && e.0.contains("Birdsong"), "{e}");
            assert!(!e.0.contains("Trace"), "{e}");
        }
        let body = br#"{"error":"invalid_grant","error_description":"AADSTS65001: not consented\r\nTrace ID: x"}"#;
        let e = parse_token_response(false, body).unwrap_err();
        assert!(e.needs_admin() && !e.is_invalid_grant());
        // A longer code that merely starts the same is something else.
        assert!(!declined("invalid_request", Some("AADSTS650012: nope")).needs_admin());
    }

    #[test]
    fn other_refusals_stay_readable() {
        let e = declined("access_denied", Some("AADSTS65004: User declined to consent.\r\nTrace ID: 1"));
        assert!(!e.needs_admin());
        assert!(e.0.contains("cancelled") && e.0.contains("approve Birdsong"), "{e}");
        let e = declined("invalid_request", Some("AADSTS50011: bad redirect\r\nTrace ID: 1\r\nTimestamp: 2"));
        assert_eq!(e.0, "The sign-in was refused: AADSTS50011: bad redirect (invalid_request)");
        let Redirect::Done(Err(e)) =
            parse_request("GET /?error=consent_required&error_description=AADSTS90094%3a+Admin&state=st HTTP/1.1\r\n", "st")
        else {
            panic!("the redirect carries an error")
        };
        assert!(e.needs_admin());
    }

    #[test]
    fn identity_scopes_are_for_sign_in_only() {
        let ms = OAuthProvider::microsoft();
        assert!(ms.scope.ends_with("openid email profile"));
        assert_eq!(
            ms.refresh_scope(),
            "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access"
        );
    }

    #[test]
    fn id_tokens_give_every_address_once() {
        let token = |json: &str| format!("h.{}.s", URL_SAFE_NO_PAD.encode(json));
        assert_eq!(
            addresses_from_id_token(&token(r#"{"email":"Pat@example.test","preferred_username":"p1@login.test","upn":"pat@example.test"}"#)),
            ["Pat@example.test", "p1@login.test"]
        );
        assert!(addresses_from_id_token(&token(r#"{"preferred_username":"+1 555"}"#)).is_empty());
        assert!(addresses_from_id_token("garbage").is_empty());
    }
}
