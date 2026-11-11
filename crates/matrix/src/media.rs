use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use birdsong_core::Attachment;
use parking_lot::{Mutex, RwLock};
use sha1::{Digest, Sha1};
use url::Url;

use crate::ssss;

const MAX_MEDIA: usize = 200 * 1024 * 1024;

static TOKENS: LazyLock<RwLock<HashMap<String, String>>> = LazyLock::new(|| RwLock::new(HashMap::new()));
static FAILED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static INFLIGHT: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Birdsong")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

pub fn set_token(host: &str, token: &str) {
    TOKENS.write().insert(host.to_string(), token.to_string());
}

fn token_for(host: &str) -> Option<String> {
    TOKENS.read().get(host).cloned()
}

pub fn file_extension(mime: &str, filename: &str) -> String {
    match mime {
        "image/png" => "png".into(),
        "image/jpeg" | "image/jpg" => "jpg".into(),
        "image/gif" => "gif".into(),
        "image/webp" => "webp".into(),
        "image/heic" => "heic".into(),
        "image/tiff" => "tiff".into(),
        m if m.starts_with("image/") => "img".into(),
        _ => Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .map_or_else(|| "bin".to_string(), str::to_ascii_lowercase),
    }
}

pub fn cache_key(url: &str, mime: &str, filename: &str) -> String {
    format!("{}.{}", hex::encode(Sha1::digest(url.as_bytes())), file_extension(mime, filename))
}

pub fn cache_dir() -> PathBuf {
    birdsong_core::paths::media()
}

pub fn decrypt_if_needed(data: &[u8], key: Option<&str>, iv: Option<&str>) -> Option<Vec<u8>> {
    let key = ssss::decode_base64(key?).filter(|k| k.len() == 32)?;
    let iv = ssss::decode_base64(iv?).filter(|v| v.len() == 16)?;
    ssss::aes_ctr(data, &key, &iv).ok()
}

fn local_file(url: &str) -> Option<PathBuf> {
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "file" {
        return None;
    }
    parsed.to_file_path().ok()
}

pub fn cached_path(att: &Attachment) -> Option<PathBuf> {
    let url = att.url.as_deref()?;
    if let Some(p) = local_file(url) {
        return p.is_file().then_some(p);
    }
    let file = cache_dir().join(cache_key(url, &att.mime_type, &att.filename));
    file.is_file().then_some(file)
}

pub(crate) async fn write_atomic(dir: &Path, file: &Path, data: &[u8]) -> anyhow::Result<()> {
    tokio::fs::create_dir_all(dir).await?;
    let tmp = file.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    tokio::fs::write(&tmp, data).await?;
    if let Err(e) = tokio::fs::rename(&tmp, file).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    Ok(())
}

pub async fn fetch(att: &Attachment) -> anyhow::Result<PathBuf> {
    fetch_with(att, None).await
}

pub async fn fetch_with(att: &Attachment, bearer: Option<&str>) -> anyhow::Result<PathBuf> {
    let url_str = att.url.as_deref().ok_or_else(|| anyhow::anyhow!("attachment has no URL"))?;
    if let Some(p) = local_file(url_str) {
        return if p.is_file() { Ok(p) } else { Err(anyhow::anyhow!("attachment file is missing")) };
    }
    let dir = cache_dir();
    let file = dir.join(cache_key(url_str, &att.mime_type, &att.filename));
    if file.is_file() {
        return Ok(file);
    }
    if FAILED.lock().contains(url_str) {
        anyhow::bail!("this attachment could not be loaded");
    }
    let gate = INFLIGHT.lock().entry(url_str.to_string()).or_default().clone();
    let _held = gate.lock().await;
    if file.is_file() {
        return Ok(file);
    }
    let url = Url::parse(url_str)?;
    if !matches!(url.scheme(), "http" | "https") {
        anyhow::bail!("unsupported attachment URL");
    }
    let bearer = bearer.map(str::to_string).or_else(|| url.host_str().and_then(token_for));
    let result = download(url, bearer.as_deref()).await;
    INFLIGHT.lock().remove(url_str);
    let raw = match result {
        Ok(r) => r,
        Err(e) => {
            FAILED.lock().insert(url_str.to_string());
            return Err(e);
        }
    };
    let bytes = if att.is_encrypted() {
        let key = att.key.clone();
        let iv = att.iv.clone();
        tokio::task::spawn_blocking(move || decrypt_if_needed(&raw, key.as_deref(), iv.as_deref()).unwrap_or(raw)).await?
    } else {
        raw
    };
    if bytes.is_empty() {
        FAILED.lock().insert(url_str.to_string());
        anyhow::bail!("the attachment was empty");
    }
    write_atomic(&dir, &file, &bytes).await?;
    Ok(file)
}

async fn download(mut url: Url, bearer: Option<&str>) -> anyhow::Result<Vec<u8>> {
    let mut auth = bearer.map(str::to_string);
    for _ in 0..6 {
        let mut req = HTTP.get(url.clone());
        if let Some(t) = &auth {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if status.is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow::anyhow!("redirect without a location"))?;
            let next = url.join(loc)?;
            if !matches!(next.scheme(), "http" | "https") {
                anyhow::bail!("redirected to an unsupported URL");
            }
            url = next;
            auth = None;
            continue;
        }
        if !status.is_success() {
            anyhow::bail!("media download failed (HTTP {})", status.as_u16());
        }
        return crate::transport::read_limited(resp, MAX_MEDIA).await;
    }
    anyhow::bail!("too many redirects")
}

pub fn clear_failures() {
    FAILED.lock().clear();
}
