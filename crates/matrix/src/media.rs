use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use birdsong_core::Attachment;
use parking_lot::{Mutex, RwLock};
use sha1::{Digest, Sha1};
use url::Url;

use crate::ssss;

const MAX_MEDIA: usize = 200 * 1024 * 1024;
/// How long a failed download is answered from memory instead of tried again. Short,
/// because the usual cause (Beeper Desktop not started yet) goes away by itself.
const FAILURE_TTL: Duration = Duration::from_secs(4);

static TOKENS: LazyLock<RwLock<HashMap<String, String>>> = LazyLock::new(|| RwLock::new(HashMap::new()));
static FAILED: LazyLock<Mutex<HashMap<String, (Instant, String)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static INFLIGHT: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Birdsong")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

/// Beeper Desktop's local API, as (base URL, token). Its `mxc://` attachments exist only
/// behind that API, which downloads and decrypts them on request.
static BEEPER: RwLock<Option<(String, String)>> = RwLock::new(None);

pub(crate) fn set_beeper(base_url: &str, token: &str) {
    *BEEPER.write() = Some((base_url.to_string(), token.to_string()));
}

/// Where to download `url` from, and the token to send if it is not the caller's.
fn source(url: &str) -> anyhow::Result<(Url, Option<String>)> {
    let parsed = Url::parse(url)?;
    match parsed.scheme() {
        "http" | "https" => Ok((parsed, None)),
        "mxc" | "localmxc" => {
            let (base, token) = BEEPER.read().clone().ok_or_else(|| anyhow::anyhow!("Beeper is not connected"))?;
            let mut serve = Url::parse(&format!("{base}/v1/assets/serve"))?;
            serve.query_pairs_mut().append_pair("url", url);
            Ok((serve, Some(token)))
        }
        _ => anyhow::bail!("unsupported attachment URL"),
    }
}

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

pub(crate) fn quarantine_value(now: std::time::SystemTime) -> String {
    let secs = now.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("0081;{secs:x};Birdsong;")
}

#[cfg(target_os = "macos")]
pub(crate) fn quarantine(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let value = quarantine_value(std::time::SystemTime::now());
    let rc = unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn quarantine(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

pub(crate) async fn write_atomic(dir: &Path, file: &Path, data: &[u8]) -> anyhow::Result<()> {
    tokio::fs::create_dir_all(dir).await?;
    let tmp = file.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    tokio::fs::write(&tmp, data).await?;
    let placed = match quarantine(&tmp) {
        Ok(()) => tokio::fs::rename(&tmp, file).await,
        Err(e) => Err(e),
    };
    if let Err(e) = placed {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    Ok(())
}

/// The reason the last download of `url` failed, if that was less than `FAILURE_TTL` ago.
fn recent_failure(url: &str) -> Option<String> {
    let mut failed = FAILED.lock();
    match failed.get(url) {
        Some((at, why)) if at.elapsed() < FAILURE_TTL => Some(why.clone()),
        Some(_) => {
            failed.remove(url);
            None
        }
        None => None,
    }
}

pub(crate) fn record_failure(url: &str, at: Instant, why: &str) {
    FAILED.lock().insert(url.to_string(), (at, why.to_string()));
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
    if let Some(why) = recent_failure(url_str) {
        anyhow::bail!(why);
    }
    let gate = INFLIGHT.lock().entry(url_str.to_string()).or_default().clone();
    let _held = gate.lock().await;
    if file.is_file() {
        return Ok(file);
    }
    let result = match source(url_str) {
        Ok((url, own)) => {
            let via_beeper = own.is_some();
            let bearer = own.or_else(|| bearer.map(str::to_string)).or_else(|| url.host_str().and_then(token_for));
            download(url, bearer.as_deref()).await.map_err(|e| if via_beeper { beeper_reason(e) } else { e })
        }
        Err(e) => Err(e),
    };
    INFLIGHT.lock().remove(url_str);
    let raw = match result {
        Ok(r) => r,
        Err(e) => {
            record_failure(url_str, Instant::now(), &e.to_string());
            return Err(e);
        }
    };
    let bytes = if att.is_encrypted() {
        let key = att.key.clone();
        let iv = att.iv.clone();
        let plain = tokio::task::spawn_blocking(move || decrypt_if_needed(&raw, key.as_deref(), iv.as_deref())).await?;
        match plain {
            Some(p) => p,
            None => {
                // Never cache the ciphertext as if it were the file.
                record_failure(url_str, Instant::now(), "the attachment could not be decrypted");
                anyhow::bail!("the attachment could not be decrypted");
            }
        }
    } else {
        raw
    };
    if bytes.is_empty() {
        record_failure(url_str, Instant::now(), "the attachment was empty");
        anyhow::bail!("the attachment was empty");
    }
    write_atomic(&dir, &file, &bytes).await?;
    Ok(file)
}

/// Says what went wrong with a Beeper download in words the person can act on.
fn beeper_reason(e: anyhow::Error) -> anyhow::Error {
    if let Some(r) = e.downcast_ref::<reqwest::Error>() {
        if r.is_connect() {
            return anyhow::anyhow!("Beeper Desktop is not running");
        }
        if r.is_timeout() {
            return anyhow::anyhow!("Beeper did not answer in time");
        }
    }
    let text = e.to_string();
    if text.contains("HTTP 401") || text.contains("HTTP 403") {
        return anyhow::anyhow!("Beeper refused the token: connect Beeper again in Settings › Accounts");
    }
    if text.contains("HTTP 404") {
        return anyhow::anyhow!("Beeper no longer has this file");
    }
    e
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
