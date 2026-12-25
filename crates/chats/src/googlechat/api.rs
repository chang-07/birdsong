//! A small Google Chat REST v1 client for user authentication.
//!
//! Requests go through `Transport`, so tests can answer with canned JSON.
//! A `429` or a `5xx` answer is retried with truncated exponential backoff,
//! and `Retry-After` wins when Google sends it.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

pub const CHAT_BASE: &str = "https://chat.googleapis.com/v1";
pub const USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";

/// Retries after the first attempt, for `429` and `5xx` answers.
const MAX_RETRIES: u32 = 5;
const MAX_WAIT: Duration = Duration::from_secs(60);
const MAX_BODY: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Get,
    Post,
    Patch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub retry_after: Option<Duration>,
    pub body: Vec<u8>,
}

#[async_trait]
pub trait Transport: Send + Sync {
    async fn call(&self, verb: Verb, url: &str, token: &str, body: Option<&Value>) -> anyhow::Result<Reply>;
}

#[async_trait]
pub trait TokenSource: Send + Sync {
    async fn token(&self) -> anyhow::Result<String>;
}

/// A fixed access token, for the probe right after sign-in.
pub struct StaticToken(pub String);

#[async_trait]
impl TokenSource for StaticToken {
    async fn token(&self) -> anyhow::Result<String> {
        Ok(self.0.clone())
    }
}

#[async_trait]
impl TokenSource for birdsong_mail::CredentialResolver {
    async fn token(&self) -> anyhow::Result<String> {
        self.access_token().await
    }
}

pub struct HttpTransport {
    http: reqwest::Client,
}

impl HttpTransport {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { http }
    }
}

impl Default for HttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn call(&self, verb: Verb, url: &str, token: &str, body: Option<&Value>) -> anyhow::Result<Reply> {
        let method = match verb {
            Verb::Get => reqwest::Method::GET,
            Verb::Post => reqwest::Method::POST,
            Verb::Patch => reqwest::Method::PATCH,
        };
        let mut req = self.http.request(method, url).bearer_auth(token);
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let bytes = resp.bytes().await?;
        if bytes.len() > MAX_BODY {
            anyhow::bail!("Google Chat sent an answer larger than {MAX_BODY} bytes");
        }
        Ok(Reply { status, retry_after, body: bytes.to_vec() })
    }
}

/// An error answer from Google, with a message a person can act on.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{}", explain(*status, code.as_deref(), message))]
pub struct ApiError {
    pub status: u16,
    /// Google's canonical status, such as `PERMISSION_DENIED`.
    pub code: Option<String>,
    pub message: String,
}

impl ApiError {
    pub fn from_reply(status: u16, body: &[u8]) -> Self {
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let err = v.get("error");
        let text = |k: &str| err.and_then(|e| e.get(k)).and_then(Value::as_str).map(str::to_string);
        let message = text("message")
            .or_else(|| v.get("error_description").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| String::from_utf8_lossy(body.get(..body.len().min(300)).unwrap_or_default()).trim().to_string());
        Self { status, code: text("status"), message }
    }

    pub fn is_rate_limit(&self) -> bool {
        self.status == 429
    }
}

/// Turns a Google error into one line that says what to do.
pub fn explain(status: u16, code: Option<&str>, message: &str) -> String {
    let lower = message.to_lowercase();
    if lower.contains("chat app not found") {
        return "Google Chat needs a configured Chat app before Birdsong can send. In Google Cloud console open APIs & Services → Google Chat API → Configuration. Enter an app name, an avatar URL and a description, then press Save.".into();
    }
    if code == Some("SERVICE_DISABLED") || lower.contains("has not been used in project") || lower.contains("api is disabled") || lower.contains("it is disabled") {
        return "The Google Chat API is not enabled in your Google Cloud project. Open APIs & Services → Library, enable Google Chat API, wait one minute, then try again.".into();
    }
    if lower.contains("insufficient authentication scopes") || lower.contains("insufficient permission") || lower.contains("access_token_scope_insufficient") {
        return "Birdsong does not have all the Google Chat permissions it needs. Reconnect the account and allow every permission on the Google screen.".into();
    }
    match status {
        401 => "Google did not accept the sign-in. Open Accounts and reconnect Google Chat.".into(),
        403 if lower.contains("workspace") || lower.contains("not available") || lower.contains("not have access") => format!(
            "Google refused access ({message}). The Google Chat API works only with Google Workspace accounts, not personal @gmail.com accounts."
        ),
        403 => format!("Google refused access: {message}"),
        404 => format!("Google Chat could not find that conversation or message: {message}"),
        429 => "Google Chat is limiting how fast Birdsong can ask. Birdsong will try again later.".into(),
        _ => format!("Google Chat returned {status}: {message}"),
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Space {
    pub name: String,
    pub display_name: Option<String>,
    pub space_type: Option<String>,
    pub single_user_bot_dm: Option<bool>,
    pub last_active_time: Option<String>,
}

impl Space {
    pub fn is_dm(&self) -> bool {
        self.space_type.as_deref() == Some("DIRECT_MESSAGE")
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    pub name: String,
    pub display_name: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Thread {
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct AttachmentRef {
    pub name: String,
    pub content_name: Option<String>,
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatMessage {
    pub name: String,
    pub sender: Option<User>,
    pub create_time: Option<String>,
    pub text: Option<String>,
    pub argument_text: Option<String>,
    pub thread: Option<Thread>,
    pub thread_reply: Option<bool>,
    pub attachment: Vec<AttachmentRef>,
    pub delete_time: Option<String>,
    /// Set when the message was edited.
    pub last_update_time: Option<String>,
    pub cards_v2: Vec<Value>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Membership {
    pub name: String,
    pub member: Option<User>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ReadState {
    pub name: String,
    pub last_read_time: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UserInfo {
    pub sub: String,
    pub email: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SpacesPage {
    spaces: Vec<Space>,
    next_page_token: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct MessagesPage {
    messages: Vec<ChatMessage>,
    next_page_token: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct MembersPage {
    memberships: Vec<Membership>,
    next_page_token: Option<String>,
}

/// A run of pages. `complete` is false when the page cap stopped the walk
/// before Google ran out of pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub complete: bool,
}

fn token_of(next: Option<String>) -> Option<String> {
    next.filter(|t| !t.is_empty())
}

pub struct Api {
    transport: Arc<dyn Transport>,
    tokens: Arc<dyn TokenSource>,
    base: String,
    userinfo: String,
    /// The first backoff wait; doubles on each retry.
    pub retry_base: Duration,
}

impl Api {
    pub fn new(transport: Arc<dyn Transport>, tokens: Arc<dyn TokenSource>) -> Self {
        Self { transport, tokens, base: CHAT_BASE.into(), userinfo: USERINFO_URL.into(), retry_base: Duration::from_secs(1) }
    }

    #[cfg(test)]
    pub fn with_base(mut self, base: &str, userinfo: &str) -> Self {
        self.base = base.into();
        self.userinfo = userinfo.into();
        self
    }

    fn url(&self, path: &str, query: &[(&str, &str)]) -> anyhow::Result<String> {
        let mut url = url::Url::parse(&format!("{}/{path}", self.base))?;
        if !query.is_empty() {
            let mut q = url.query_pairs_mut();
            for (k, v) in query {
                q.append_pair(k, v);
            }
        }
        Ok(url.into())
    }

    async fn request<T: serde::de::DeserializeOwned>(&self, verb: Verb, url: &str, body: Option<&Value>) -> anyhow::Result<T> {
        let mut attempt = 0;
        loop {
            let token = self.tokens.token().await?;
            let reply = self.transport.call(verb, url, &token, body).await?;
            if (200..300).contains(&reply.status) {
                let bytes = if reply.body.is_empty() { b"{}".as_slice() } else { reply.body.as_slice() };
                return serde_json::from_slice(bytes)
                    .map_err(|e| anyhow::anyhow!("Google Chat sent an answer Birdsong could not read: {e}"));
            }
            let retryable = reply.status == 429 || matches!(reply.status, 500 | 502 | 503 | 504);
            if !retryable || attempt >= MAX_RETRIES {
                return Err(ApiError::from_reply(reply.status, &reply.body).into());
            }
            let wait = reply.retry_after.unwrap_or_else(|| self.retry_base.saturating_mul(1 << attempt)).min(MAX_WAIT);
            tracing::debug!(status = reply.status, ?wait, "Google Chat asked Birdsong to wait");
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }

    pub async fn user_info(&self) -> anyhow::Result<UserInfo> {
        let url = self.userinfo.clone();
        self.request(Verb::Get, &url, None).await
    }

    /// Every space the user is in, at most `max_pages` pages of 1000.
    pub async fn spaces(&self, max_pages: usize) -> anyhow::Result<Paged<Space>> {
        let mut items = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..max_pages {
            let mut query = vec![("pageSize", "1000")];
            if let Some(t) = &token {
                query.push(("pageToken", t));
            }
            let page: SpacesPage = self.request(Verb::Get, &self.url("spaces", &query)?, None).await?;
            items.extend(page.spaces);
            token = token_of(page.next_page_token);
            if token.is_none() {
                return Ok(Paged { items, complete: true });
            }
        }
        Ok(Paged { items, complete: false })
    }

    /// Messages created after `after` (an RFC 3339 time), oldest first.
    pub async fn messages_after(&self, space: &str, after: &str, page_size: usize, max_pages: usize) -> anyhow::Result<Paged<ChatMessage>> {
        let filter = format!("createTime > \"{after}\"");
        let size = page_size.clamp(1, 1000).to_string();
        let path = format!("{space}/messages");
        let mut items = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..max_pages {
            let mut query = vec![("pageSize", size.as_str()), ("filter", filter.as_str()), ("orderBy", "createTime ASC")];
            if let Some(t) = &token {
                query.push(("pageToken", t));
            }
            let page: MessagesPage = self.request(Verb::Get, &self.url(&path, &query)?, None).await?;
            items.extend(page.messages);
            token = token_of(page.next_page_token);
            if token.is_none() {
                return Ok(Paged { items, complete: true });
            }
        }
        Ok(Paged { items, complete: false })
    }

    /// The newest `count` messages, oldest first.
    pub async fn latest_messages(&self, space: &str, count: usize) -> anyhow::Result<Vec<ChatMessage>> {
        let size = count.clamp(1, 1000).to_string();
        let path = format!("{space}/messages");
        let query = [("pageSize", size.as_str()), ("orderBy", "createTime DESC")];
        let page: MessagesPage = self.request(Verb::Get, &self.url(&path, &query)?, None).await?;
        let mut items = page.messages;
        items.reverse();
        Ok(items)
    }

    pub async fn members(&self, space: &str, max_pages: usize) -> anyhow::Result<Vec<Membership>> {
        let path = format!("{space}/members");
        let mut items = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..max_pages {
            let mut query = vec![("pageSize", "1000")];
            if let Some(t) = &token {
                query.push(("pageToken", t));
            }
            let page: MembersPage = self.request(Verb::Get, &self.url(&path, &query)?, None).await?;
            items.extend(page.memberships);
            token = token_of(page.next_page_token);
            if token.is_none() {
                break;
            }
        }
        Ok(items)
    }

    pub async fn read_state(&self, space: &str) -> anyhow::Result<ReadState> {
        let path = format!("users/me/{space}/spaceReadState");
        self.request(Verb::Get, &self.url(&path, &[])?, None).await
    }

    /// Marks the space read up to `time` (RFC 3339).
    pub async fn mark_read(&self, space: &str, time: &str) -> anyhow::Result<ReadState> {
        let path = format!("users/me/{space}/spaceReadState");
        let body = json!({ "lastReadTime": time });
        self.request(Verb::Patch, &self.url(&path, &[("updateMask", "lastReadTime")])?, Some(&body)).await
    }

    pub async fn message(&self, name: &str) -> anyhow::Result<ChatMessage> {
        self.request(Verb::Get, &self.url(name, &[])?, None).await
    }

    /// Posts `text` to the space. With `thread`, the message joins that thread,
    /// or starts a new one if the thread is gone.
    ///
    /// `request_id` makes the create idempotent: Google returns the message
    /// already made with that id instead of a second copy. The retry loop in
    /// `request` sends the same URL, so a `5xx` retry cannot post twice.
    pub async fn create_message(&self, space: &str, text: &str, thread: Option<&str>, request_id: &str) -> anyhow::Result<ChatMessage> {
        let path = format!("{space}/messages");
        let (url, body) = match thread {
            Some(t) => (
                self.url(&path, &[("requestId", request_id), ("messageReplyOption", "REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD")])?,
                json!({ "text": text, "thread": { "name": t } }),
            ),
            None => (self.url(&path, &[("requestId", request_id)])?, json!({ "text": text })),
        };
        self.request(Verb::Post, &url, Some(&body)).await
    }
}
