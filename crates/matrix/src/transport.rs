use std::time::Duration;

use parking_lot::RwLock;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Method;
use serde_json::{Map, Value};
use url::Url;

pub(crate) const MAX_BODY: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct MatrixError {
    pub message: String,
    pub status: u16,
    pub errcode: Option<String>,
    pub retry_after_ms: Option<u64>,
}

impl MatrixError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), status: 0, errcode: None, retry_after_ms: None }
    }

    pub fn is_auth_failure(&self) -> bool {
        self.status == 401 || matches!(self.errcode.as_deref(), Some("M_UNKNOWN_TOKEN" | "M_MISSING_TOKEN"))
    }

    pub fn is_not_found(&self) -> bool {
        self.status == 404
    }

    fn from_response(status: u16, body: &[u8]) -> Self {
        let json: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        Self {
            message: json.get("error").and_then(Value::as_str).map_or_else(|| format!("HTTP {status}"), str::to_string),
            status,
            errcode: json.get("errcode").and_then(Value::as_str).map(str::to_string),
            retry_after_ms: json.get("retry_after_ms").and_then(Value::as_u64),
        }
    }
}

pub(crate) fn escape(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b'=')
    .remove(b':')
    .remove(b'@');

const SEGMENT_KEEP_SLASH: &AsciiSet = &SEGMENT.remove(b'/');

pub(crate) fn segment(value: &str) -> String {
    utf8_percent_encode(value, SEGMENT).to_string()
}

pub(crate) fn build_url(homeserver: &Url, encoded_path: &str, query: &[(&str, &str)]) -> Option<Url> {
    if homeserver.cannot_be_a_base() || !matches!(homeserver.scheme(), "http" | "https") {
        return None;
    }
    let base = homeserver.path().strip_suffix('/').unwrap_or(homeserver.path());
    let path = if encoded_path.starts_with('/') { format!("{base}{encoded_path}") } else { format!("{base}/{encoded_path}") };
    if path.contains(['?', '#']) {
        return None;
    }
    let mut url = homeserver.clone();
    url.set_path(&path);
    if url.path() != path {
        return None;
    }
    url.set_fragment(None);
    if query.is_empty() {
        url.set_query(None);
    } else {
        url.set_query(None);
        let mut pairs = url.query_pairs_mut();
        for (k, v) in query {
            pairs.append_pair(k, v);
        }
    }
    Some(url)
}

fn mxc_parts(mxc: &str) -> Option<(&str, &str)> {
    let rest = mxc.strip_prefix("mxc://")?;
    let (server, id) = rest.split_once('/')?;
    if server.is_empty() || id.is_empty() {
        return None;
    }
    Some((server, id))
}

pub fn thumbnail_url(mxc: &str, homeserver: &Url) -> Option<Url> {
    let (server, id) = mxc_parts(mxc)?;
    build_url(
        homeserver,
        &format!("/_matrix/client/v1/media/thumbnail/{}/{}", segment(server), segment(id)),
        &[("width", "96"), ("height", "96"), ("method", "crop")],
    )
}

pub fn download_url(mxc: &str, homeserver: &Url) -> Option<Url> {
    let (server, id) = mxc_parts(mxc)?;
    let s = utf8_percent_encode(server, SEGMENT).to_string();
    let i = utf8_percent_encode(id, SEGMENT_KEEP_SLASH).to_string();
    build_url(homeserver, &format!("/_matrix/client/v1/media/download/{s}/{i}"), &[])
}

pub(crate) async fn read_limited(mut resp: reqwest::Response, limit: usize) -> anyhow::Result<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > limit as u64) {
        anyhow::bail!("response too large");
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len() + chunk.len() > limit {
            anyhow::bail!("response too large");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub(crate) fn client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(20))
        .user_agent("Birdsong")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

pub(crate) struct Http {
    pub client: reqwest::Client,
    pub homeserver: Url,
    token: RwLock<Option<String>>,
}

impl Http {
    pub fn new(homeserver: Url, token: Option<String>) -> Self {
        Self { client: client(Duration::from_secs(90)), homeserver, token: RwLock::new(token) }
    }

    pub fn token(&self) -> Option<String> {
        self.token.read().clone()
    }

    pub fn set_token(&self, token: Option<String>) {
        *self.token.write() = token;
    }

    pub async fn raw(&self, method: Method, path: &str, query: &[(&str, &str)], body: Option<Vec<u8>>) -> Result<Vec<u8>, anyhow::Error> {
        let url = build_url(&self.homeserver, path, query).ok_or_else(|| MatrixError::new(format!("could not build a URL for {path}")))?;
        let mut req = self.client.request(method, url);
        if let Some(t) = self.token() {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.header(reqwest::header::CONTENT_TYPE, "application/json").body(b);
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let data = read_limited(resp, MAX_BODY).await?;
        if !(200..300).contains(&status) {
            return Err(MatrixError::from_response(status, &data).into());
        }
        Ok(data)
    }

    pub async fn request(&self, method: Method, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> anyhow::Result<Map<String, Value>> {
        let body = body.map(serde_json::to_vec).transpose()?;
        let data = self.raw(method, path, query, body).await?;
        Ok(match serde_json::from_slice::<Value>(&data) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        })
    }

    pub async fn get(&self, path: &str, query: &[(&str, &str)]) -> anyhow::Result<Map<String, Value>> {
        self.request(Method::GET, path, query, None).await
    }
}

pub(crate) fn matrix_error(e: &anyhow::Error) -> Option<&MatrixError> {
    e.downcast_ref::<MatrixError>()
}

pub(crate) fn is_not_found(e: &anyhow::Error) -> bool {
    matrix_error(e).is_some_and(MatrixError::is_not_found)
}
