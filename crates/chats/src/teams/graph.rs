//! A small Microsoft Graph client: bearer tokens, `@odata.nextLink` paging,
//! throttling (429/503 with `Retry-After`) and readable errors.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0/";

/// Retries after a throttled or unavailable reply before giving up.
const MAX_RETRIES: u32 = 3;
/// Longest `Retry-After` one call sleeps through; a longer one returns `Throttled`.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Supplies access tokens. `invalidate` drops a cached token after Graph said 401.
#[async_trait]
pub trait TokenSource: Send + Sync {
    async fn token(&self) -> anyhow::Result<String>;
    fn invalidate(&self) {}
}

/// A fixed token, used during sign-in before the account is saved.
pub struct StaticToken(pub String);

#[async_trait]
impl TokenSource for StaticToken {
    async fn token(&self) -> anyhow::Result<String> {
        Ok(self.0.clone())
    }
}

/// An error reply from Graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl GraphError {
    pub fn from_body(status: u16, body: &[u8]) -> Self {
        let json: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let err = json.get("error");
        let field = |k: &str| err.and_then(|e| e.get(k)).and_then(Value::as_str).unwrap_or_default().to_string();
        Self { status, code: field("code"), message: field("message") }
    }

    /// Graph refuses Teams chat calls for personal Microsoft accounts.
    pub fn is_personal_account(&self) -> bool {
        let m = self.message.to_lowercase();
        m.contains("msa") || m.contains("personal microsoft account") || m.contains("consumer")
    }

    pub fn is_auth(&self) -> bool {
        self.status == 401
    }

    pub fn is_forbidden(&self) -> bool {
        self.status == 403
    }

    /// The sign-in or the permissions are wrong: only the user can fix it, so
    /// retrying quickly does not help.
    pub fn needs_user(&self) -> bool {
        self.is_auth() || self.is_forbidden() || self.is_personal_account()
    }
}

impl std::fmt::Display for GraphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let said = if self.message.is_empty() { self.code.clone() } else { self.message.clone() };
        if self.is_personal_account() {
            return write!(
                f,
                "Teams chats need a work or school Microsoft account. Personal Microsoft accounts (Outlook.com, Hotmail, Live) cannot use Teams through Microsoft Graph."
            );
        }
        match self.status {
            401 => write!(
                f,
                "Microsoft rejected the Teams sign-in (the token expired or was revoked). Open Accounts and reconnect Teams. ({said})"
            ),
            403 => write!(
                f,
                "Birdsong has no permission to read Teams chats. Add the Microsoft Graph delegated permission Chat.ReadWrite to the app registration; your organization's admin may have to grant consent. ({said})"
            ),
            s => write!(f, "Microsoft Graph returned {s}: {said}"),
        }
    }
}

impl std::error::Error for GraphError {}

/// Graph asked to wait longer than one call may sleep. The round stops and
/// the connector waits `wait` before the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throttled {
    pub wait: Duration,
}

impl std::fmt::Display for Throttled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Microsoft Graph is limiting requests; Birdsong tries again in {} s.", self.wait.as_secs())
    }
}

impl std::error::Error for Throttled {}

#[derive(Debug, serde::Deserialize)]
pub struct Page<T> {
    #[serde(default = "Vec::new")]
    pub value: Vec<T>,
    #[serde(rename = "@odata.nextLink", default)]
    pub next_link: Option<String>,
}

#[derive(Clone)]
pub struct GraphClient {
    http: reqwest::Client,
    base: url::Url,
    tokens: Arc<dyn TokenSource>,
}

impl GraphClient {
    pub fn new(tokens: Arc<dyn TokenSource>) -> anyhow::Result<Self> {
        Self::with_base(tokens, GRAPH_BASE)
    }

    pub fn with_base(tokens: Arc<dyn TokenSource>, base: &str) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Ok(Self { http, base: url::Url::parse(base)?, tokens })
    }

    /// Resolves a relative path against the API base, or checks that an absolute
    /// `@odata.nextLink` stays on the same host so the token never leaves Graph.
    pub fn url(&self, path: &str, query: &[(&str, &str)]) -> anyhow::Result<url::Url> {
        let mut url = if path.starts_with("http://") || path.starts_with("https://") {
            let u = url::Url::parse(path)?;
            if u.host_str() != self.base.host_str() || u.port_or_known_default() != self.base.port_or_known_default() {
                anyhow::bail!("Microsoft Graph sent a next-page link to another host ({})", u.host_str().unwrap_or("?"));
            }
            u
        } else {
            self.base.join(path.trim_start_matches('/'))?
        };
        if !query.is_empty() {
            // Spaces as %20, not `+`: OData filters are read with %20 in Graph's docs.
            let mut q = url.query().map(str::to_string).unwrap_or_default();
            for (k, v) in query {
                if !q.is_empty() {
                    q.push('&');
                }
                q.push_str(&format!("{}={}", query_encode(k), query_encode(v)));
            }
            url.set_query(Some(&q));
        }
        Ok(url)
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> anyhow::Result<T> {
        let url = self.url(path, query)?;
        let v = self.send(Method::GET, url, None).await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn post(&self, path: &str, body: &Value) -> anyhow::Result<Value> {
        let url = self.url(path, &[])?;
        self.send(Method::POST, url, Some(body)).await
    }

    /// Reads up to `max_pages` pages, following `@odata.nextLink`.
    pub async fn pages<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        max_pages: usize,
    ) -> anyhow::Result<(Vec<T>, bool)> {
        let mut out = Vec::new();
        let mut page: Page<T> = self.get(path, query).await?;
        let mut read = 1;
        loop {
            out.append(&mut page.value);
            match page.next_link.take() {
                Some(next) if read < max_pages => {
                    page = self.get(&next, &[]).await?;
                    read += 1;
                }
                Some(_) => return Ok((out, true)),
                None => return Ok((out, false)),
            }
        }
    }

    async fn send(&self, method: Method, url: url::Url, body: Option<&Value>) -> anyhow::Result<Value> {
        let mut refreshed = false;
        let mut attempt = 0;
        loop {
            let token = self.tokens.token().await?;
            let mut req = self.http.request(method.clone(), url.clone()).bearer_auth(token);
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = req.send().await.map_err(|e| anyhow::anyhow!("could not reach Microsoft Graph: {e}"))?;
            let status = resp.status();
            let retry_after = retry_after(resp.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()));
            let bytes = resp.bytes().await.map_err(|e| anyhow::anyhow!("Microsoft Graph reply was cut off: {e}"))?;
            if status.is_success() {
                if bytes.is_empty() {
                    return Ok(Value::Null);
                }
                return Ok(serde_json::from_slice(&bytes)?);
            }
            if status == StatusCode::UNAUTHORIZED && !refreshed {
                refreshed = true;
                self.tokens.invalidate();
                continue;
            }
            let throttled = retryable(&method, status);
            if throttled && attempt < MAX_RETRIES {
                let wait = retry_after.unwrap_or_else(|| Duration::from_secs(2u64.pow(attempt + 1)));
                if wait <= MAX_RETRY_AFTER {
                    tracing::debug!(%url, ?wait, "Graph throttled the request");
                    tokio::time::sleep(wait).await;
                    attempt += 1;
                    continue;
                }
            }
            if throttled && let Some(wait) = retry_after.filter(|w| *w > MAX_RETRY_AFTER) {
                return Err(Throttled { wait }.into());
            }
            return Err(GraphError::from_body(status.as_u16(), &bytes).into());
        }
    }
}

/// True when a failed request may be sent again. A `429` means Graph refused
/// the request before it ran, so any method may retry. A `503` or `504` can
/// come after a POST already ran, and a second POST would send the message
/// twice, so only a GET retries on those.
pub fn retryable(method: &Method, status: StatusCode) -> bool {
    match status {
        StatusCode::TOO_MANY_REQUESTS => true,
        StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT => *method == Method::GET,
        _ => false,
    }
}

fn query_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~$,:/".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `Retry-After` as seconds (Graph never sends the HTTP-date form).
pub fn retry_after(header: Option<&str>) -> Option<Duration> {
    header?.trim().parse::<u64>().ok().map(Duration::from_secs)
}
