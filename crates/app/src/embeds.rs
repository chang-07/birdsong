use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::theme::Theme;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub url: String,
    pub site: String,
    pub title: String,
    pub description: String,
    pub image_url: Option<String>,
    #[serde(skip)]
    pub image: Option<PathBuf>,
    #[serde(default)]
    pub direct_image: bool,
}

#[derive(Clone)]
enum State {
    Loading,
    Ready(Box<Preview>),
    Failed,
}

static STATES: LazyLock<Mutex<HashMap<String, State>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static GENERATION: AtomicU64 = AtomicU64::new(0);
static URL: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r#"https?://[^\s<>"'`]+"#).ok());
static META: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r#"(?is)<meta\s+[^>]*>"#).ok());
static ATTR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?is)([a-z:_-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).ok());
static TITLE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r#"(?is)<title[^>]*>(.*?)</title>"#).ok());

const MAX_PAGE: usize = 768 * 1024;
const MAX_IMAGE: usize = 6 * 1024 * 1024;
const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

actions!(link_previews, [ToggleLinkPreviews]);

const DEFAULTS_KEY: &str = "embeds.linkPreviews";

/// Link previews fetch every URL in a message from this device, which tells the
/// link's host (often the sender) your IP address. So they are off until the
/// user turns them on.
static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if !on {
        STATES.lock().clear();
    }
    GENERATION.fetch_add(1, Ordering::Relaxed);
    crate::media::request_redraw();
}

/// Turns link previews on or off, saves the choice and redraws.
pub fn choose(on: bool, cx: &mut App) {
    set_enabled(on);
    save_setting(on);
    cx.refresh_windows();
}

pub fn install(model: &Entity<crate::model::Model>, cx: &mut App) {
    set_enabled(saved_setting().unwrap_or(false));
    let m = model.clone();
    cx.on_action(move |_: &ToggleLinkPreviews, cx| {
        let on = !enabled();
        choose(on, cx);
        let text = if on { "Link previews are on: Birdsong will fetch links you receive" } else { "Link previews are off" };
        m.update(cx, |_, cx| cx.emit(crate::model::ModelEvent::Toast(text.into())));
        cx.refresh_windows();
    });
}

#[cfg(target_os = "macos")]
fn saved_setting() -> Option<bool> {
    use objc2_foundation::{NSString, NSUserDefaults};
    let d = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str(DEFAULTS_KEY);
    d.objectForKey(&key).map(|_| d.boolForKey(&key))
}

#[cfg(target_os = "macos")]
fn save_setting(on: bool) {
    use objc2_foundation::{NSString, NSUserDefaults};
    NSUserDefaults::standardUserDefaults().setBool_forKey(on, &NSString::from_str(DEFAULTS_KEY));
}

#[cfg(not(target_os = "macos"))]
fn saved_setting() -> Option<bool> {
    let _ = DEFAULTS_KEY;
    None
}

#[cfg(not(target_os = "macos"))]
fn save_setting(_: bool) {}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub fn first_url(text: &str) -> Option<String> {
    let re = URL.as_ref()?;
    re.find_iter(text).map(|m| trim_url(m.as_str())).find(|u| url::Url::parse(u).is_ok_and(|p| p.host_str().is_some_and(|h| h.contains('.'))))
}

fn trim_url(raw: &str) -> String {
    let mut s = raw.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '"']).to_string();
    while s.ends_with(')') && s.matches('(').count() < s.matches(')').count() {
        s.pop();
    }
    while s.ends_with(']') && s.matches('[').count() < s.matches(']').count() {
        s.pop();
    }
    s
}

pub fn is_image_url(u: &str) -> bool {
    let path = url::Url::parse(u).map(|p| p.path().to_ascii_lowercase()).unwrap_or_default();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|e| path.ends_with(e))
}

fn decode(s: &str) -> String {
    let mut out = s
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    if let Ok(re) = Regex::new(r"&#(x?)([0-9a-fA-F]+);") {
        out = re
            .replace_all(&out, |c: &regex::Captures| {
                let hex = c.get(1).is_some_and(|m| !m.as_str().is_empty());
                let n = c.get(2).and_then(|m| u32::from_str_radix(m.as_str(), if hex { 16 } else { 10 }).ok());
                n.and_then(char::from_u32).map(String::from).unwrap_or_default()
            })
            .into_owned();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_html(page_url: &str, html: &str) -> Option<Preview> {
    let (meta, attr) = (META.as_ref()?, ATTR.as_ref()?);
    let head = html.get(..html.find("</head>").unwrap_or(html.len()).min(html.len())).unwrap_or(html);
    let mut tags: HashMap<String, String> = HashMap::new();
    for m in meta.find_iter(head) {
        let mut key = None;
        let mut content = None;
        for c in attr.captures_iter(m.as_str()) {
            let name = c.get(1).map(|v| v.as_str().to_ascii_lowercase()).unwrap_or_default();
            let value = c.get(2).or(c.get(3)).or(c.get(4)).map(|v| v.as_str().to_string()).unwrap_or_default();
            match name.as_str() {
                "property" | "name" | "itemprop" => key = Some(value.to_ascii_lowercase()),
                "content" => content = Some(value),
                _ => {}
            }
        }
        if let (Some(k), Some(v)) = (key, content) {
            tags.entry(k).or_insert_with(|| decode(&v));
        }
    }
    let get = |keys: &[&str]| keys.iter().find_map(|k| tags.get(*k).filter(|v| !v.is_empty()).cloned());
    let base = url::Url::parse(page_url).ok()?;
    let title = get(&["og:title", "twitter:title"])
        .or_else(|| TITLE.as_ref()?.captures(head)?.get(1).map(|m| decode(m.as_str())))
        .unwrap_or_default();
    let description = get(&["og:description", "twitter:description", "description"]).unwrap_or_default();
    let image_url = get(&["og:image:secure_url", "og:image", "og:image:url", "twitter:image", "twitter:image:src"])
        .and_then(|i| base.join(&i).ok())
        .filter(|u| u.scheme() == "https" || u.scheme() == "http")
        .map(|u| u.to_string());
    let site = get(&["og:site_name", "application-name"])
        .unwrap_or_else(|| base.host_str().unwrap_or_default().trim_start_matches("www.").to_string());
    if title.is_empty() && description.is_empty() && image_url.is_none() {
        return None;
    }
    Some(Preview {
        url: page_url.to_string(),
        site,
        title: clip(&title, 200),
        description: clip(&description, 400),
        image_url,
        image: None,
        direct_image: false,
    })
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>().trim_end()) }
}

fn fx_status(u: &str) -> Option<String> {
    let p = url::Url::parse(u).ok()?;
    let host = p.host_str()?.trim_start_matches("www.").trim_start_matches("mobile.");
    if !matches!(host, "x.com" | "twitter.com") {
        return None;
    }
    let parts: Vec<&str> = p.path_segments()?.collect();
    let (user, kind, id) = (parts.first()?, parts.get(1)?, parts.get(2)?);
    (*kind == "status" && id.chars().all(|c| c.is_ascii_digit())).then(|| format!("https://api.fxtwitter.com/{user}/status/{id}"))
}

fn parse_fx(page_url: &str, json: &serde_json::Value) -> Option<Preview> {
    let tweet = json.get("tweet")?;
    let author = tweet.get("author")?;
    let name = author.get("name").and_then(|v| v.as_str()).unwrap_or_default();
    let handle = author.get("screen_name").and_then(|v| v.as_str()).unwrap_or_default();
    let text = tweet.get("text").and_then(|v| v.as_str()).unwrap_or_default();
    let media = tweet.get("media").and_then(|m| m.get("all")).and_then(|a| a.as_array()).and_then(|a| a.first());
    let image_url = media
        .and_then(|m| m.get("thumbnail_url").or(m.get("url")))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Some(Preview {
        url: page_url.to_string(),
        site: "X".into(),
        title: if handle.is_empty() { name.to_string() } else { format!("{name} (@{handle})") },
        description: clip(text, 400),
        image_url,
        image: None,
        direct_image: false,
    })
}

fn cache_dir() -> PathBuf {
    birdsong_core::paths::link_previews()
}

fn key(u: &str) -> String {
    hex::encode(Sha1::digest(u.as_bytes())).chars().take(24).collect()
}

fn client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(UA)
        .timeout(Duration::from_secs(8))
        // A system proxy would resolve names itself and skip the address vetting below.
        .no_proxy()
        .dns_resolver(std::sync::Arc::new(VettedResolver))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 6 || !public_url(attempt.url()) { attempt.stop() } else { attempt.follow() }
        }))
        .build()
        .ok()
}

/// True for addresses that are safe to fetch from: not loopback, private,
/// link-local, CGNAT, multicast, unspecified, reserved or documentation space,
/// including IPv4 addresses smuggled inside IPv6 (mapped, compatible, NAT64, 6to4).
pub fn is_public_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v) => is_public_v4(v),
        IpAddr::V6(v) => {
            let s = v.segments();
            let embedded = |hi: u16, lo: u16| std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
            // ::ffff:a.b.c.d (mapped) and ::a.b.c.d (compatible, also covers :: and ::1).
            if s[..5].iter().all(|x| *x == 0) && (s[5] == 0xffff || s[5] == 0) {
                return is_public_v4(embedded(s[6], s[7]));
            }
            // 64:ff9b::/96 NAT64 carries an IPv4 address in the last 32 bits.
            if s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|x| *x == 0) {
                return is_public_v4(embedded(s[6], s[7]));
            }
            // 2002::/16 6to4 carries one in bits 16..48.
            if s[0] == 0x2002 {
                return is_public_v4(embedded(s[1], s[2]));
            }
            !(v.is_unspecified()
                || v.is_loopback()
                || v.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local (deprecated)
                || (s[0] == 0x2001 && s[1] == 0) // 2001::/32 Teredo
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                || (s[0] == 0x0100 && s[1..4].iter().all(|x| *x == 0))) // 100::/64 discard
        }
    }
}

fn is_public_v4(v: std::net::Ipv4Addr) -> bool {
    let o = v.octets();
    !(v.is_unspecified()
        || v.is_loopback()
        || v.is_private()
        || v.is_link_local()
        || v.is_broadcast()
        || v.is_multicast()
        || o[0] == 0 // 0.0.0.0/8 "this network"
        || (o[0] == 100 && (64..128).contains(&o[1])) // 100.64.0.0/10 CGNAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF protocol
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // TEST-NET-1
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // TEST-NET-2
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // TEST-NET-3
        || o[0] >= 240) // reserved and broadcast
}

/// Keep only the public addresses a name resolved to.
fn vet(addrs: impl Iterator<Item = std::net::SocketAddr>) -> Vec<std::net::SocketAddr> {
    addrs.filter(|a| is_public_ip(a.ip())).collect()
}

/// Resolves names ourselves and hands the HTTP client only vetted addresses, so
/// the connection goes to the IP we checked (no second lookup to rebind) and every
/// redirect hop is vetted the same way.
struct VettedResolver;

impl reqwest::dns::Resolve for VettedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let found = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let public = vet(found);
            if public.is_empty() {
                let refused: Box<dyn std::error::Error + Send + Sync> = format!("{host} does not resolve to a public address").into();
                return Err(refused);
            }
            Ok(Box::new(public.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub fn public_url(u: &reqwest::Url) -> bool {
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    match u.host() {
        // Names are vetted again when they resolve (see `VettedResolver`).
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d != "localhost" && !d.ends_with(".localhost") && !d.ends_with(".local") && !d.ends_with(".internal") && d.contains('.')
        }
        Some(url::Host::Ipv4(ip)) => is_public_ip(std::net::IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => is_public_ip(std::net::IpAddr::V6(ip)),
        None => false,
    }
}

async fn read_limited(resp: reqwest::Response, limit: usize) -> Option<Vec<u8>> {
    let mut resp = resp;
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        buf.extend_from_slice(&chunk);
        if buf.len() >= limit {
            break;
        }
    }
    Some(buf)
}

async fn fetch_image(c: &reqwest::Client, u: &str, dir: &std::path::Path) -> Option<PathBuf> {
    if !reqwest::Url::parse(u).is_ok_and(|p| public_url(&p)) {
        return None;
    }
    let resp = c.get(u).send().await.ok()?.error_for_status().ok()?;
    let bytes = read_limited(resp, MAX_IMAGE).await?;
    if bytes.len() >= MAX_IMAGE {
        return None;
    }
    let format = crate::avatar::format_of(&bytes)?;
    // Previews are drawn at most 320 pt wide; keep a 640 px copy, not the original.
    let (bytes, format) = if format == ImageFormat::Gif {
        (bytes, format)
    } else {
        tokio::task::spawn_blocking(move || shrink_preview(bytes, format)).await.ok()?
    };
    let ext = match format {
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Gif => "gif",
        ImageFormat::Webp => "webp",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tiff",
        _ => "png",
    };
    let path = dir.join(format!("{}.{ext}", key(u)));
    birdsong_core::storage::write_private(&path, &bytes).ok()?;
    Some(path)
}

pub const PREVIEW_PX: u32 = 640;

/// Re-encodes `bytes` at most `PREVIEW_PX` on its longer side (PNG if it has alpha,
/// JPEG otherwise). Returns the input unchanged if it is small or won't decode.
fn shrink_preview(bytes: Vec<u8>, format: ImageFormat) -> (Vec<u8>, ImageFormat) {
    let Ok(img) = image::load_from_memory(&bytes) else { return (bytes, format) };
    if img.width() <= PREVIEW_PX && img.height() <= PREVIEW_PX {
        return (bytes, format);
    }
    let small = img.resize(PREVIEW_PX, PREVIEW_PX, image::imageops::FilterType::Triangle);
    let mut out = std::io::Cursor::new(Vec::new());
    let encoded = if small.color().has_alpha() {
        small.write_to(&mut out, image::ImageFormat::Png).map(|()| ImageFormat::Png)
    } else {
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88).encode_image(&small.to_rgb8()).map(|()| ImageFormat::Jpeg)
    };
    match encoded {
        Ok(f) => (out.into_inner(), f),
        Err(_) => (bytes, format),
    }
}

fn cached_image(dir: &std::path::Path, u: &str) -> Option<PathBuf> {
    let k = key(u);
    ["png", "jpg", "gif", "webp", "bmp", "tiff"].iter().map(|e| dir.join(format!("{k}.{e}"))).find(|p| p.exists())
}

async fn load(u: String) -> Option<Preview> {
    let dir = cache_dir();
    birdsong_core::storage::ensure_private_dir(&dir).ok()?;
    let meta = dir.join(format!("{}.json", key(&u)));
    if let Ok(data) = std::fs::read(&meta)
        && let Ok(mut p) = serde_json::from_slice::<Preview>(&data)
    {
        p.image = p.image_url.as_deref().and_then(|i| cached_image(&dir, i));
        if p.image.is_some() || p.image_url.is_none() {
            shrink(&mut p, &dir).await;
            return Some(p);
        }
    }
    if !reqwest::Url::parse(&u).is_ok_and(|p| public_url(&p)) {
        return None;
    }
    let c = client()?;
    let mut preview = if is_image_url(&u) {
        Preview { url: u.clone(), image_url: Some(u.clone()), direct_image: true, ..Default::default() }
    } else if let Some(api) = fx_status(&u) {
        let json: serde_json::Value = c.get(api).send().await.ok()?.json().await.ok()?;
        parse_fx(&u, &json)?
    } else {
        let resp = c.get(&u).header("Accept", "text/html,application/xhtml+xml").send().await.ok()?.error_for_status().ok()?;
        let final_url = resp.url().to_string();
        let ctype = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
        if ctype.starts_with("image/") {
            Preview { url: u.clone(), image_url: Some(final_url), direct_image: true, ..Default::default() }
        } else if ctype.contains("html") || ctype.is_empty() {
            let body = read_limited(resp, MAX_PAGE).await?;
            let mut p = parse_html(&final_url, &String::from_utf8_lossy(&body))?;
            p.url = u.clone();
            p
        } else {
            return None;
        }
    };
    if let Some(i) = preview.image_url.clone() {
        preview.image = match cached_image(&dir, &i) {
            Some(p) => Some(p),
            None => fetch_image(&c, &i, &dir).await,
        };
    }
    if preview.direct_image && preview.image.is_none() {
        return None;
    }
    if let Ok(data) = serde_json::to_vec(&preview) {
        let _ = birdsong_core::storage::write_private(&meta, &data);
    }
    shrink(&mut preview, &dir).await;
    Some(preview)
}

async fn shrink(p: &mut Preview, dir: &std::path::Path) {
    let Some(src) = p.image.clone() else { return };
    let (w, h, cover) = if p.direct_image { (640, 640, false) } else { (640, 336, true) };
    let thumbs = dir.join("thumbs");
    if let Ok(Some(small)) = tokio::task::spawn_blocking(move || crate::media::thumbnail(&src, &thumbs, w, h, cover)).await {
        p.image = Some(small);
    }
}

pub fn lookup(u: &str) -> Option<Preview> {
    let mut states = STATES.lock();
    match states.get(u) {
        Some(State::Ready(p)) => return Some((**p).clone()),
        Some(_) => return None,
        None => {}
    }
    if !enabled() {
        return None;
    }
    let rt = crate::media::runtime()?;
    if std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some() && std::env::var_os("BIRDSONG_SNAPSHOT_EMBEDS").is_none() {
        return None;
    }
    states.insert(u.to_string(), State::Loading);
    let owned = u.to_string();
    rt.spawn(async move {
        let result = load(owned.clone()).await;
        STATES.lock().insert(owned, result.map_or(State::Failed, |p| State::Ready(Box::new(p))));
        GENERATION.fetch_add(1, Ordering::Relaxed);
        crate::media::request_redraw();
    });
    None
}

#[cfg(feature = "snapshot")]
pub fn seed(p: Preview) {
    STATES.lock().insert(p.url.clone(), State::Ready(Box::new(p)));
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub fn card(t: &Theme, owner: &str, u: &str, out: bool) -> Option<AnyElement> {
    if !enabled() {
        return None;
    }
    let p = lookup(u)?;
    let open = p.url.clone();
    let id = SharedString::from(format!("embed-{owner}"));
    if p.direct_image {
        let path = p.image?;
        return Some(
            div()
                .id(id)
                .max_w(px(320.))
                .rounded(px(14.))
                .overflow_hidden()
                .cursor_pointer()
                .on_click(move |_, _, cx| cx.open_url(&open))
                .child(img(path).max_w(px(320.)).max_h(px(320.)).object_fit(ObjectFit::Contain))
                .into_any_element(),
        );
    }
    let host = p.site.clone();
    Some(
        div()
            .id(id)
            .w(px(320.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .rounded(px(14.))
            .overflow_hidden()
            .border_1()
            .border_color(t.border)
            .bg(t.raised)
            .cursor_pointer()
            .hover(|s| s.border_color(t.text4))
            .on_click(move |_, _, cx| cx.open_url(&open))
            .when(out, |d| d.ml_auto())
            .children(p.image.map(|path| img(path).w_full().h(px(168.)).flex_shrink_0().object_fit(ObjectFit::Cover)))
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(12.))
                    .py(px(9.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(11.)).text_color(t.text3).truncate().child(host))
                    .when(!p.title.is_empty(), |d| {
                        d.child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).flex_shrink_0().child(clip(&p.title, 110)))
                    })
                    .when(!p.description.is_empty(), |d| {
                        d.child(div().text_size(px(12.)).line_height(px(16.)).text_color(t.text2).flex_shrink_0().child(clip(&p.description, 160)))
                    }),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::{first_url, fx_status, is_image_url, is_public_ip, parse_html, public_url, vet};

    #[test]
    fn private_targets_are_refused() {
        let ok = |u: &str| reqwest::Url::parse(u).is_ok_and(|p| public_url(&p));
        assert!(ok("https://example.com/a"));
        assert!(ok("http://93.184.216.34/"));
        for bad in ["http://localhost:8080", "http://127.0.0.1/", "http://192.168.1.1/", "http://10.0.0.5/", "http://169.254.169.254/",
            "http://[::1]/", "http://printer.local/", "file:///etc/passwd", "http://100.100.1.1/", "http://intranet/"] {
            assert!(!ok(bad), "{bad}");
        }
    }

    #[test]
    fn address_classifier_covers_every_private_range() {
        let public = |s: &str| s.parse::<std::net::IpAddr>().is_ok_and(is_public_ip);
        for good in ["93.184.216.34", "8.8.8.8", "1.1.1.1", "100.63.255.255", "100.128.0.1", "2606:4700:4700::1111", "2a00:1450:4001::200e", "::ffff:8.8.8.8", "64:ff9b::808:808", "2002:808:808::1"] {
            assert!(public(good), "{good} should be public");
        }
        for bad in [
            "127.0.0.1", "127.255.255.254", "0.0.0.0", "0.1.2.3", "10.0.0.1", "172.16.0.1", "172.31.255.255", "192.168.1.1", "169.254.169.254",
            "100.64.0.1", "100.127.255.255", "224.0.0.1", "239.255.255.250", "255.255.255.255", "240.0.0.1", "192.0.0.8", "192.0.2.1", "198.18.0.1",
            "198.51.100.1", "203.0.113.1", "::", "::1", "fe80::1", "fc00::1", "fd12:3456::1", "fec0::1", "ff02::1", "ff0e::1", "2001:db8::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2", "100::1",
            // IPv4 hidden inside IPv6
            "::ffff:127.0.0.1", "::ffff:10.0.0.1", "::ffff:192.168.0.10", "::ffff:169.254.169.254", "::ffff:100.64.0.1", "::127.0.0.1", "::10.1.2.3",
            "64:ff9b::7f00:1", "64:ff9b::a00:1", "2002:7f00:1::1", "2002:c0a8:101::1",
        ] {
            assert!(!public(bad), "{bad} must be refused");
        }
    }

    #[test]
    fn urls_with_hidden_private_literals_are_refused() {
        let ok = |u: &str| reqwest::Url::parse(u).is_ok_and(|p| public_url(&p));
        for bad in ["http://[::ffff:127.0.0.1]/", "http://[::ffff:7f00:1]/", "http://[::127.0.0.1]/", "http://[64:ff9b::7f00:1]/", "http://2130706433/", "http://0x7f.1/", "http://127.1/"] {
            assert!(!ok(bad), "{bad}");
        }
        assert!(ok("http://[2606:4700:4700::1111]/"));
    }

    #[test]
    fn resolved_addresses_are_filtered_to_public_ones() {
        let addrs = ["127.0.0.1:0", "10.0.0.5:0", "[::1]:0", "[::ffff:192.168.1.1]:0", "93.184.216.34:0", "[2606:4700:4700::1111]:0"]
            .iter()
            .filter_map(|a| a.parse::<std::net::SocketAddr>().ok());
        let kept: Vec<String> = vet(addrs).iter().map(|a| a.ip().to_string()).collect();
        assert_eq!(kept, ["93.184.216.34", "2606:4700:4700::1111"]);
        // A name that only maps to private space (what a rebinding or nip.io host does) yields nothing.
        let only_private = ["127.0.0.1:0"].iter().filter_map(|a| a.parse::<std::net::SocketAddr>().ok());
        assert!(vet(only_private).is_empty());
    }

    #[test]
    fn previews_are_off_by_default() {
        assert!(!super::enabled());
        assert!(super::lookup("https://example.com/a").is_none());
    }

    #[test]
    fn finds_and_trims_urls() {
        assert_eq!(first_url("see https://example.com/a?b=1)."), Some("https://example.com/a?b=1".into()));
        assert_eq!(first_url("(https://en.wikipedia.org/wiki/Rust_(language))"), Some("https://en.wikipedia.org/wiki/Rust_(language)".into()));
        assert_eq!(first_url("no links here"), None);
        assert_eq!(first_url("http://localhost:3000"), None);
    }

    #[test]
    fn reads_open_graph() {
        let html = r#"<html><head><title>Fallback</title>
            <meta property="og:title" content="A &amp; B">
            <meta content="Short description" name="description">
            <meta property='og:image' content='/img/card.png'>
            <meta property="og:site_name" content="Example"></head><body><meta property="og:title" content="ignored"></body>"#;
        let p = parse_html("https://example.com/post/1", html);
        let p = p.as_ref();
        assert_eq!(p.map(|p| p.title.as_str()), Some("A & B"));
        assert_eq!(p.map(|p| p.description.as_str()), Some("Short description"));
        assert_eq!(p.and_then(|p| p.image_url.as_deref()), Some("https://example.com/img/card.png"));
        assert_eq!(p.map(|p| p.site.as_str()), Some("Example"));
    }

    #[test]
    fn falls_back_to_title_and_host() {
        let p = parse_html("https://www.example.org/x", "<head><title> Plain  page </title></head>");
        assert_eq!(p.as_ref().map(|p| (p.title.as_str(), p.site.as_str())), Some(("Plain page", "example.org")));
        assert!(parse_html("https://example.org", "<head></head>").is_none());
    }

    #[test]
    fn recognises_tweets_and_images() {
        assert_eq!(fx_status("https://x.com/someone/status/123?s=20"), Some("https://api.fxtwitter.com/someone/status/123".into()));
        assert_eq!(fx_status("https://example.com/someone/status/123"), None);
        assert!(is_image_url("https://example.com/a/photo.JPG?w=2"));
        assert!(!is_image_url("https://example.com/page"));
    }

    #[test]
    #[ignore]
    fn live_fetch() {
        let Ok(rt) = tokio::runtime::Runtime::new() else { return };
        for u in ["https://www.rust-lang.org/", "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "https://github.com/zed-industries/zed", "https://x.com/jack/status/20"] {
            let p = rt.block_on(super::load(u.to_string()));
            println!("{u} -> {:?}", p.map(|p| (p.site, p.title, p.description.chars().take(60).collect::<String>(), p.image.is_some())));
        }
    }
}
