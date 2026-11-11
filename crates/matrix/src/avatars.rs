use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use parking_lot::RwLock;
use sha1::{Digest, Sha1};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub url: String,
    pub bearer: Option<String>,
}

static SOURCES: LazyLock<RwLock<HashMap<String, Source>>> = LazyLock::new(|| RwLock::new(HashMap::new()));
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| crate::transport::client(Duration::from_secs(20)));

const MAX_AVATAR: usize = 16 * 1024 * 1024;

pub fn register(handle: &str, url: &str, bearer: Option<&str>) {
    let source = Source { url: url.to_string(), bearer: bearer.map(str::to_string) };
    let mut s = SOURCES.write();
    if s.get(handle) != Some(&source) {
        s.insert(handle.to_string(), source);
    }
}

pub fn source(handle: &str) -> Option<Source> {
    SOURCES.read().get(handle).cloned()
}

pub(crate) fn cache_key(url: &str) -> String {
    hex::encode(Sha1::digest(url.as_bytes()))
}

fn local_file(url: &str) -> Option<PathBuf> {
    if let Some(rest) = url.strip_prefix("file://") {
        let decoded = percent_encoding::percent_decode_str(rest).decode_utf8().ok()?;
        return Some(PathBuf::from(decoded.into_owned()));
    }
    url.starts_with('/').then(|| PathBuf::from(url))
}

pub fn cached(handle: &str) -> Option<PathBuf> {
    let s = source(handle)?;
    if let Some(p) = local_file(&s.url) {
        return p.is_file().then_some(p);
    }
    let file = birdsong_core::paths::avatars().join(cache_key(&s.url));
    file.is_file().then_some(file)
}

pub async fn fetch(handle: &str) -> anyhow::Result<Option<PathBuf>> {
    let Some(s) = source(handle) else { return Ok(None) };
    if let Some(p) = local_file(&s.url) {
        return Ok(p.is_file().then_some(p));
    }
    let dir = birdsong_core::paths::avatars();
    let file = dir.join(cache_key(&s.url));
    if file.is_file() {
        return Ok(Some(file));
    }
    let url = url::Url::parse(&s.url)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Ok(None);
    }
    let mut req = HTTP.get(url);
    if let Some(b) = &s.bearer {
        req = req.bearer_auth(b);
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let data = crate::transport::read_limited(resp, MAX_AVATAR).await?;
    if data.is_empty() {
        return Ok(None);
    }
    crate::media::write_atomic(&dir, &file, &data).await?;
    Ok(Some(file))
}
