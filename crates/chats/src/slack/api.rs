//! A small client for the Slack Web API: form-encoded POSTs with a bearer
//! token, `ok: false` turned into typed errors, and 429 answers retried after
//! the `Retry-After` delay Slack asks for.

use std::time::Duration;

use serde_json::Value;

pub const DEFAULT_BASE_URL: &str = "https://slack.com/api";

const MAX_BODY: usize = 32 * 1024 * 1024;
/// How many 429 answers one call sits out before it gives up.
const MAX_RATE_RETRIES: usize = 4;
/// The longest single wait a `Retry-After` header may impose.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

/// Slack answered `ok: false`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub method: String,
    /// Slack's error code, e.g. `invalid_auth`, `missing_scope`.
    pub code: String,
    /// For `missing_scope`: the scope the method needs.
    pub needed: Option<String>,
}

impl ApiError {
    /// The token no longer works: revoked, the app was removed, or the user
    /// was deactivated. Retrying will not help.
    pub fn is_auth(&self) -> bool {
        matches!(
            self.code.as_str(),
            "invalid_auth" | "not_authed" | "token_revoked" | "token_expired" | "account_inactive" | "no_permission" | "org_login_required"
        )
    }

    pub fn is_missing_scope(&self) -> bool {
        self.code == "missing_scope"
    }

    /// A sentence the account screen can show.
    pub fn describe(&self) -> String {
        if self.is_auth() {
            return format!(
                "Slack rejected the token ({}). The token was revoked or the app was removed. Set up this workspace again.",
                self.code
            );
        }
        if self.is_missing_scope() {
            let scope = self.needed.as_deref().unwrap_or("a scope");
            return format!(
                "The Slack app lacks the {scope} scope (needed by {}). Add it under OAuth & Permissions → User Token Scopes, reinstall the app, and paste the new token.",
                self.method
            );
        }
        format!("Slack {} failed: {}", self.method, self.code)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

impl std::error::Error for ApiError {}

/// The first `ApiError` in an error chain, if any.
pub fn api_error(e: &anyhow::Error) -> Option<&ApiError> {
    e.chain().find_map(|c| c.downcast_ref::<ApiError>())
}

/// A sentence for the account screen: Slack's own error made readable.
pub fn describe(e: &anyhow::Error) -> String {
    api_error(e).map_or_else(|| format!("{e:#}"), ApiError::describe)
}

/// What `auth.test` says about a token.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Identity {
    pub team: String,
    pub team_id: String,
    pub user: String,
    pub user_id: String,
    pub url: String,
    /// The scopes the token holds, from the `x-oauth-scopes` header.
    pub scopes: Vec<String>,
}

#[derive(Clone)]
pub struct SlackClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for SlackClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackClient").field("base", &self.base).finish_non_exhaustive()
    }
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .connect_timeout(Duration::from_secs(20))
        .user_agent("Birdsong")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(Duration::from_secs(30), Duration::from_secs)
        .min(MAX_RETRY_AFTER)
}

async fn read_limited(mut resp: reqwest::Response) -> anyhow::Result<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > MAX_BODY as u64) {
        anyhow::bail!("Slack response too large");
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len() + chunk.len() > MAX_BODY {
            anyhow::bail!("Slack response too large");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

impl SlackClient {
    pub fn new(token: &str) -> Self {
        Self::with_base(DEFAULT_BASE_URL, token)
    }

    pub fn with_base(base: &str, token: &str) -> Self {
        Self { base: base.trim_end_matches('/').to_string(), token: token.trim().to_string(), http: http_client() }
    }

    /// Calls a Web API method and returns the whole JSON answer.
    pub async fn call(&self, method: &str, params: &[(&str, String)]) -> anyhow::Result<Value> {
        self.call_with_headers(method, params).await.map(|(v, _)| v)
    }

    async fn call_with_headers(&self, method: &str, params: &[(&str, String)]) -> anyhow::Result<(Value, reqwest::header::HeaderMap)> {
        let url = format!("{}/{method}", self.base);
        let mut rate_waits = 0;
        loop {
            let resp = self.http.post(&url).bearer_auth(&self.token).form(params).send().await?;
            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            if status == 429 {
                let wait = retry_after(&headers);
                if rate_waits >= MAX_RATE_RETRIES {
                    anyhow::bail!("Slack is rate-limiting {method}; try again in {} s", wait.as_secs());
                }
                rate_waits += 1;
                tracing::debug!("Slack {method} rate-limited; waiting {} s", wait.as_secs());
                tokio::time::sleep(wait).await;
                continue;
            }
            let data = read_limited(resp).await?;
            if !(200..300).contains(&status) {
                let detail: String = String::from_utf8_lossy(&data).chars().take(200).collect();
                anyhow::bail!("Slack {method} returned HTTP {status}: {detail}");
            }
            let v: Value = serde_json::from_slice(&data).map_err(|e| anyhow::anyhow!("Slack {method} sent bad JSON: {e}"))?;
            if v.get("ok").and_then(Value::as_bool) != Some(true) {
                let code = v.get("error").and_then(Value::as_str).unwrap_or("unknown_error").to_string();
                if code == "ratelimited" && rate_waits < MAX_RATE_RETRIES {
                    rate_waits += 1;
                    tokio::time::sleep(retry_after(&headers)).await;
                    continue;
                }
                let needed = v.get("needed").and_then(Value::as_str).map(str::to_string);
                return Err(ApiError { method: method.to_string(), code, needed }.into());
            }
            return Ok((v, headers));
        }
    }

    /// Calls a cursor-paginated method until it runs out of pages or reaches
    /// `max_pages`, and returns every item under `key`.
    pub async fn paginate(&self, method: &str, params: &[(&str, String)], key: &str, max_pages: usize) -> anyhow::Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..max_pages {
            let mut p = params.to_vec();
            if let Some(c) = &cursor {
                p.push(("cursor", c.clone()));
            }
            let v = self.call(method, &p).await?;
            if let Some(items) = v.get(key).and_then(Value::as_array) {
                out.extend(items.iter().cloned());
            }
            cursor = next_cursor(&v);
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    pub async fn auth_test(&self) -> anyhow::Result<Identity> {
        let (v, headers) = self.call_with_headers("auth.test", &[]).await?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let scopes = headers
            .get("x-oauth-scopes")
            .and_then(|h| h.to_str().ok())
            .map(|h| h.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        Ok(Identity { team: s("team"), team_id: s("team_id"), user: s("user"), user_id: s("user_id"), url: s("url"), scopes })
    }
}

/// `response_metadata.next_cursor`, when there is another page.
pub fn next_cursor(v: &Value) -> Option<String> {
    v.get("response_metadata")
        .and_then(|m| m.get("next_cursor"))
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
}
