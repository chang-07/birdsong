//! Update check. At launch (at most once a day after a successful check) and from
//! "Check for Updates…", Birdsong asks for the latest release and compares its version
//! with the running one. When it is newer, a dialog offers to open the download page.
//! Nothing is downloaded or installed by the app. Errors are silent for the launch check.
//!
//! The source is the GitHub releases API, or the JSON file at `BIRDSONG_UPDATE_URL` when
//! that variable was set at build time. The only request is one GET; it carries no
//! account or message data. Pre-releases are offered only to pre-release builds.

use std::cmp::Ordering;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::*;

actions!(birdsong_update, [CheckForUpdates, ShowLicenses]);

/// The GitHub repository releases come from (`git remote -v`).
pub const REPO: &str = "chang-07/birdsong";
const LATEST_API: &str = "https://api.github.com/repos/chang-07/birdsong/releases/latest";
const RELEASES_PAGE: &str = "https://github.com/chang-07/birdsong/releases";
const LAST_CHECK_KEY: &str = "update.lastCheck";
const NOTIFIED_KEY: &str = "update.notifiedVersion";
const DAY_SECS: f64 = 24. * 60. * 60.;

// ---------- versions ----------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ident {
    // Numeric identifiers sort before alphanumeric ones (semver 11.4.3).
    Num(u64),
    Alpha(String),
}

/// A semantic version: `MAJOR.MINOR.PATCH[-PRE][+BUILD]`, with an optional leading `v`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<Ident>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
        let s = s.split('+').next().unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        let patch = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(p) => p
                .split('.')
                .map(|id| match id.parse::<u64>() {
                    Ok(n) => Some(Ident::Num(n)),
                    Err(_) if id.is_empty() => None,
                    Err(_) => Some(Ident::Alpha(id.to_string())),
                })
                .collect::<Option<Vec<_>>>()?,
        };
        Some(Version { major, minor, patch, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            // A pre-release sorts before the release it leads to.
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// True when `tag` names a newer version than `current`. Unparsable input is never newer.
pub fn is_newer(tag: &str, current: &str) -> bool {
    match (Version::parse(tag), Version::parse(current)) {
        (Some(t), Some(c)) => t > c,
        _ => false,
    }
}

/// The running version: the bundle's CFBundleShortVersionString, or the crate version
/// when not run from a bundle.
pub fn current_version() -> String {
    bundle_contents()
        .and_then(|c| plist::Value::from_file(c.join("Info.plist")).ok())
        .and_then(|v| v.as_dictionary()?.get("CFBundleShortVersionString")?.as_string().map(str::to_string))
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

/// The bundle build number (CFBundleVersion), if run from a bundle.
pub fn build_number() -> Option<String> {
    bundle_contents()
        .and_then(|c| plist::Value::from_file(c.join("Info.plist")).ok())
        .and_then(|v| v.as_dictionary()?.get("CFBundleVersion")?.as_string().map(str::to_string))
}

/// `Birdsong.app/Contents` when this executable is inside a bundle.
fn bundle_contents() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let contents = exe.parent()?.parent()?;
    contents.join("Info.plist").is_file().then(|| contents.to_path_buf())
}

// ---------- licenses ----------

/// THIRD_PARTY_NOTICES: in the bundle's Resources, or the repo copy for `cargo run`.
pub fn notices_path() -> Option<PathBuf> {
    let bundled = bundle_contents().map(|c| c.join("Resources/THIRD_PARTY_NOTICES.txt"));
    let dev = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../THIRD_PARTY_NOTICES"));
    bundled.filter(|p| p.is_file()).or_else(|| dev.is_file().then_some(dev))
}

/// Opens the third-party license notices in the default text editor.
pub fn open_licenses() {
    if let Some(path) = notices_path() {
        let _ = std::process::Command::new("open").arg("-t").arg(path).spawn();
    }
}

// ---------- the check ----------

/// Where releases are announced. Set `BIRDSONG_UPDATE_URL` when building to read a small
/// JSON file (see [`Feed`]) from that https address instead of the GitHub API.
const FEED_URL: Option<&str> = option_env!("BIRDSONG_UPDATE_URL");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Github,
    Feed(&'static str),
}

fn source() -> Source {
    match FEED_URL.map(str::trim) {
        Some(u) if !u.is_empty() => Source::Feed(u),
        _ => Source::Github,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub notes: Option<String>,
    /// Marked as a pre-release by GitHub, or the version has a `-PRE` suffix.
    pub prerelease: bool,
}

/// Why a check gave no answer. A check that worked but found nothing newer is not an error.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CheckError {
    /// HTTP 404: no published release (or the repository is not public).
    NotFound,
    /// HTTP 403 or 429 from GitHub, or 429 from a feed.
    RateLimited,
    /// No connection, a timeout, or another HTTP status.
    Unreachable(String),
    /// The answer did not have a usable version or download address.
    Invalid(String),
}

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckError::NotFound => f.write_str("no release found (HTTP 404)"),
            CheckError::RateLimited => f.write_str("rate limited"),
            CheckError::Unreachable(e) => write!(f, "unreachable: {e}"),
            CheckError::Invalid(e) => write!(f, "invalid answer: {e}"),
        }
    }
}

impl CheckError {
    /// The text of the dialog after a manual check.
    fn message(&self, source: Source) -> &'static str {
        match (self, source) {
            (CheckError::NotFound, _) => "No release found. Try again later.",
            (CheckError::RateLimited, Source::Github) => "GitHub rate limit — try again later.",
            (CheckError::RateLimited, Source::Feed(_)) => "The update server is busy — try again later.",
            (CheckError::Unreachable(_), Source::Github) => "GitHub could not be reached. Try again later.",
            (CheckError::Unreachable(_), Source::Feed(_)) => "The update server could not be reached. Try again later.",
            (CheckError::Invalid(_), _) => "The update information could not be read. Try again later.",
        }
    }
}

/// Maps a non-success HTTP status to an error.
fn status_error(status: u16, source: Source) -> CheckError {
    match (status, source) {
        (404, _) => CheckError::NotFound,
        (403 | 429, Source::Github) | (429, Source::Feed(_)) => CheckError::RateLimited,
        _ => CheckError::Unreachable(format!("HTTP {status}")),
    }
}

struct Updates {
    rt: tokio::runtime::Handle,
    available: Option<Release>,
}

impl Global for Updates {}

/// The newer release found by the last check, if any.
pub fn available(cx: &App) -> Option<Release> {
    cx.try_global::<Updates>().and_then(|u| u.available.clone())
}

fn disabled() -> bool {
    std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some() || std::env::var_os("BIRDSONG_BENCH_OUT").is_some() || std::env::var_os("BIRDSONG_NO_UPDATE_CHECK").is_some()
}

/// Registers the checker. It checks at launch, then once a day while Birdsong keeps
/// running (it can stay in the menu bar for weeks), each time the last check is a
/// day old.
pub fn install(rt: tokio::runtime::Handle, cx: &mut App) {
    cx.set_global(Updates { rt, available: None });
    if disabled() {
        return;
    }
    check_if_due(cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(DUE_POLL).await;
            cx.update(check_if_due);
        }
    })
    .detach();
}

/// How often the app looks whether a daily check is due. The look is one read of
/// the stored time; the network is used only when a check is due.
const DUE_POLL: Duration = Duration::from_secs(60 * 60);

fn is_due(now: f64, last: f64) -> bool {
    now - last >= DAY_SECS
}

fn check_if_due(cx: &mut App) {
    let now = now_secs();
    if !is_due(now, defaults::last_check()) {
        return;
    }
    check(false, cx);
}

/// "Check for Updates…": always checks and always reports the result.
pub fn check_now(cx: &mut App) {
    check(true, cx);
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.)
}

fn check(manual: bool, cx: &mut App) {
    let Some(rt) = cx.try_global::<Updates>().map(|u| u.rt.clone()) else { return };
    let task = rt.spawn(fetch_latest(source()));
    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = task.await.unwrap_or_else(|e| Err(CheckError::Unreachable(e.to_string())));
        cx.update(|cx| report(result, manual, cx));
    })
    .detach();
}

/// True when `rel` should be offered to a user running `current`. Pre-releases are only
/// offered to people who already run a pre-release.
fn should_offer(rel: &Release, current: &str) -> bool {
    let current_is_pre = Version::parse(current).is_some_and(|v| !v.pre.is_empty());
    is_newer(&rel.version, current) && (!rel.prerelease || current_is_pre)
}

fn report(result: Result<Release, CheckError>, manual: bool, cx: &mut App) {
    let current = current_version();
    let rel = match result {
        Err(e) => {
            tracing::info!("update check failed: {e}");
            if manual {
                prompt(cx, "Couldn't check for updates", e.message(source()), None);
            }
            return;
        }
        Ok(rel) => rel,
    };
    // A definitive answer: wait a day before the next launch check.
    defaults::set_last_check(now_secs());
    if should_offer(&rel, &current) {
        if cx.has_global::<Updates>() {
            cx.global_mut::<Updates>().available = Some(rel.clone());
        }
        if manual || defaults::notified() != rel.version {
            defaults::set_notified(&rel.version);
            let title = format!("Birdsong {} is available", rel.version.trim_start_matches(['v', 'V']));
            let mut detail = format!("You have {current}. Download the new version, then replace the app in Applications.");
            if let Some(notes) = rel.notes.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                detail.push_str("\n\n");
                detail.push_str(&clip(notes, 600));
            }
            prompt(cx, &title, &detail, Some(rel.url));
        }
        cx.refresh_windows();
    } else if manual {
        prompt(cx, "Birdsong is up to date", &format!("Version {current} is the latest."), None);
    }
}

fn clip(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// A native dialog on the front window. With `download`, it offers to open that page.
fn prompt(cx: &mut App, title: &str, detail: &str, download: Option<String>) {
    let Some(handle) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
    let answers: &[&str] = if download.is_some() { &["Download", "Later"] } else { &["OK"] };
    let Ok(rx) = handle.update(cx, |_, window, cx| window.prompt(PromptLevel::Info, title, Some(detail), answers, cx)) else { return };
    let Some(url) = download else { return };
    cx.spawn(async move |cx: &mut AsyncApp| {
        if let Ok(0) = rx.await {
            cx.update(|cx| cx.open_url(&url));
        }
    })
    .detach();
}

#[derive(serde::Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Only pages of this repository are opened; anything else falls back to the releases list.
fn release_url(html_url: Option<&str>) -> String {
    match html_url {
        Some(u) if u.starts_with(&format!("https://github.com/{REPO}/releases/")) => u.to_string(),
        _ => RELEASES_PAGE.to_string(),
    }
}

fn has_pre_suffix(version: &str) -> bool {
    Version::parse(version).is_some_and(|v| !v.pre.is_empty())
}

fn parse_github(body: &[u8]) -> Result<Release, CheckError> {
    let rel: GithubRelease = serde_json::from_slice(body).map_err(|e| CheckError::Invalid(e.to_string()))?;
    if rel.draft {
        return Err(CheckError::NotFound);
    }
    if Version::parse(&rel.tag_name).is_none() {
        return Err(CheckError::Invalid(format!("tag {:?} is not a version", rel.tag_name)));
    }
    Ok(Release {
        url: release_url(rel.html_url.as_deref()),
        prerelease: rel.prerelease || has_pre_suffix(&rel.tag_name),
        notes: rel.body,
        version: rel.tag_name,
    })
}

/// The file `BIRDSONG_UPDATE_URL` points at:
/// `{ "version": "0.1.1", "url": "https://…/Birdsong-0.1.1.dmg", "notes": "…" }`.
#[derive(serde::Deserialize)]
struct Feed {
    version: String,
    url: String,
    #[serde(default)]
    notes: Option<String>,
}

/// True for an absolute `https://` address with a host.
fn is_https(u: &str) -> bool {
    url::Url::parse(u).is_ok_and(|p| p.scheme() == "https" && p.host_str().is_some_and(|h| !h.is_empty()))
}

fn parse_feed(body: &[u8]) -> Result<Release, CheckError> {
    let feed: Feed = serde_json::from_slice(body).map_err(|e| CheckError::Invalid(e.to_string()))?;
    if Version::parse(&feed.version).is_none() {
        return Err(CheckError::Invalid(format!("{:?} is not a version", feed.version)));
    }
    if !is_https(&feed.url) {
        return Err(CheckError::Invalid("the download address is not https".into()));
    }
    Ok(Release { prerelease: has_pre_suffix(&feed.version), version: feed.version, url: feed.url, notes: feed.notes })
}

async fn fetch_latest(source: Source) -> Result<Release, CheckError> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("Birdsong/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| CheckError::Unreachable(e.to_string()))?;
    let request = match source {
        Source::Github => client.get(LATEST_API).header("Accept", "application/vnd.github+json").header("X-GitHub-Api-Version", "2022-11-28"),
        Source::Feed(feed) => {
            if !is_https(feed) {
                return Err(CheckError::Invalid("BIRDSONG_UPDATE_URL is not an https address".into()));
            }
            client.get(feed).header("Accept", "application/json")
        }
    };
    let resp = request.send().await.map_err(|e| CheckError::Unreachable(e.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(status_error(status.as_u16(), source));
    }
    let body = resp.bytes().await.map_err(|e| CheckError::Unreachable(e.to_string()))?;
    match source {
        Source::Github => parse_github(&body),
        Source::Feed(_) => parse_feed(&body),
    }
}

// ---------- stored state ----------

#[cfg(target_os = "macos")]
mod defaults {
    use objc2_foundation::{NSString, NSUserDefaults};

    pub fn last_check() -> f64 {
        NSUserDefaults::standardUserDefaults().doubleForKey(&NSString::from_str(super::LAST_CHECK_KEY))
    }

    pub fn set_last_check(t: f64) {
        NSUserDefaults::standardUserDefaults().setDouble_forKey(t, &NSString::from_str(super::LAST_CHECK_KEY));
    }

    pub fn notified() -> String {
        NSUserDefaults::standardUserDefaults().stringForKey(&NSString::from_str(super::NOTIFIED_KEY)).map(|s| s.to_string()).unwrap_or_default()
    }

    pub fn set_notified(v: &str) {
        let value = NSString::from_str(v);
        unsafe { NSUserDefaults::standardUserDefaults().setObject_forKey(Some(&value), &NSString::from_str(super::NOTIFIED_KEY)) };
    }
}

#[cfg(not(target_os = "macos"))]
mod defaults {
    pub fn last_check() -> f64 {
        0.
    }
    pub fn set_last_check(_: f64) {}
    pub fn notified() -> String {
        String::new()
    }
    pub fn set_notified(_: &str) {}
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_check_is_due_once_a_day() {
        assert!(is_due(DAY_SECS, 0.));
        assert!(is_due(10. * DAY_SECS, 9. * DAY_SECS));
        assert!(!is_due(10. * DAY_SECS, 9.5 * DAY_SECS));
    }

    #[test]
    fn newer_versions_are_detected() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(is_newer("0.10.0", "0.9.0"), "numeric, not string, compare");
        assert!(is_newer("V2.0.0", "v1.99.99"));
    }

    #[test]
    fn same_or_older_versions_are_not_newer() {
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("v0.1.0+build.5", "0.1.0"), "build metadata is ignored");
    }

    #[test]
    fn pre_releases_sort_before_the_release() {
        assert!(is_newer("v1.0.0", "1.0.0-beta.2"));
        assert!(!is_newer("v1.0.0-beta.2", "1.0.0"));
        assert!(is_newer("v1.0.0-beta.11", "1.0.0-beta.2"));
        assert!(is_newer("v1.0.0-rc.1", "1.0.0-beta.9"));
        assert!(is_newer("v1.0.0-alpha.beta", "1.0.0-alpha.1"));
        assert!(is_newer("v1.0.0-alpha.1", "1.0.0-alpha"));
    }

    #[test]
    fn junk_is_never_newer() {
        assert!(!is_newer("latest", "0.1.0"));
        assert!(!is_newer("v1.2.3.4", "0.1.0"));
        assert!(!is_newer("v1.0.0-", "0.1.0"));
        assert!(!is_newer("v2.0.0", "not a version"));
        assert!(Version::parse("1.2").is_some());
    }

    #[test]
    fn only_this_repositorys_pages_are_opened() {
        assert_eq!(release_url(Some("https://github.com/chang-07/birdsong/releases/tag/v0.2.0")), "https://github.com/chang-07/birdsong/releases/tag/v0.2.0");
        assert_eq!(release_url(Some("https://evil.example/releases/")), RELEASES_PAGE);
        assert_eq!(release_url(None), RELEASES_PAGE);
    }

    #[test]
    fn crate_version_parses() {
        assert!(Version::parse(env!("CARGO_PKG_VERSION")).is_some());
    }

    fn rel(version: &str, prerelease: bool) -> Release {
        Release { version: version.into(), url: RELEASES_PAGE.into(), notes: None, prerelease }
    }

    #[test]
    fn pre_releases_are_offered_only_to_pre_release_builds() {
        assert!(should_offer(&rel("v0.2.0", false), "0.1.0"));
        assert!(!should_offer(&rel("v0.2.0-beta.1", true), "0.1.0"));
        assert!(!should_offer(&rel("v0.2.0", true), "0.1.0"), "GitHub's prerelease flag counts too");
        assert!(should_offer(&rel("v0.2.0-beta.2", true), "0.2.0-beta.1"));
        assert!(should_offer(&rel("v0.2.0", false), "0.2.0-beta.1"));
        assert!(!should_offer(&rel("v0.1.0", false), "0.1.0"));
    }

    #[test]
    fn feed_json_parses() {
        let r = parse_feed(br#"{ "version": "0.1.1", "url": "https://example.com/Birdsong-0.1.1.dmg", "notes": "Fixes." }"#).unwrap();
        assert_eq!(r, Release { version: "0.1.1".into(), url: "https://example.com/Birdsong-0.1.1.dmg".into(), notes: Some("Fixes.".into()), prerelease: false });
        let r = parse_feed(br#"{ "version": "v0.2.0-rc.1", "url": "https://example.com/b.dmg" }"#).unwrap();
        assert!(r.prerelease);
        assert_eq!(r.notes, None);
    }

    #[test]
    fn feed_json_is_rejected_when_unsafe_or_broken() {
        assert!(matches!(parse_feed(br#"{ "version": "0.1.1", "url": "http://example.com/b.dmg" }"#), Err(CheckError::Invalid(_))));
        assert!(matches!(parse_feed(br#"{ "version": "0.1.1", "url": "file:///tmp/b.dmg" }"#), Err(CheckError::Invalid(_))));
        assert!(matches!(parse_feed(br#"{ "version": "0.1.1", "url": "javascript:alert(1)" }"#), Err(CheckError::Invalid(_))));
        assert!(matches!(parse_feed(br#"{ "version": "latest", "url": "https://example.com/b.dmg" }"#), Err(CheckError::Invalid(_))));
        assert!(matches!(parse_feed(br#"{ "url": "https://example.com/b.dmg" }"#), Err(CheckError::Invalid(_))));
        assert!(matches!(parse_feed(b"<html>"), Err(CheckError::Invalid(_))));
    }

    #[test]
    fn github_json_parses() {
        let body = br#"{ "tag_name": "v0.2.0", "html_url": "https://github.com/chang-07/birdsong/releases/tag/v0.2.0", "body": "Notes", "draft": false, "prerelease": false }"#;
        let r = parse_github(body).unwrap();
        assert_eq!(r.version, "v0.2.0");
        assert_eq!(r.url, "https://github.com/chang-07/birdsong/releases/tag/v0.2.0");
        assert_eq!(r.notes.as_deref(), Some("Notes"));
        assert!(!r.prerelease);
        assert!(parse_github(br#"{ "tag_name": "v0.3.0", "prerelease": true }"#).unwrap().prerelease);
        assert_eq!(parse_github(br#"{ "tag_name": "v0.3.0", "draft": true }"#), Err(CheckError::NotFound));
        assert!(matches!(parse_github(br#"{ "tag_name": "nightly" }"#), Err(CheckError::Invalid(_))));
    }

    #[test]
    fn http_statuses_get_distinct_messages() {
        assert_eq!(status_error(404, Source::Github), CheckError::NotFound);
        assert_eq!(status_error(403, Source::Github), CheckError::RateLimited);
        assert_eq!(status_error(429, Source::Github), CheckError::RateLimited);
        assert!(matches!(status_error(500, Source::Github), CheckError::Unreachable(_)));
        assert!(matches!(status_error(403, Source::Feed("https://example.com/latest.json")), CheckError::Unreachable(_)));
        assert_eq!(CheckError::NotFound.message(Source::Github), "No release found. Try again later.");
        assert_eq!(CheckError::RateLimited.message(Source::Github), "GitHub rate limit — try again later.");
        assert_ne!(CheckError::NotFound.message(Source::Github), CheckError::Unreachable(String::new()).message(Source::Github));
    }

    #[test]
    fn long_notes_are_clipped() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("abcdef", 3), "abc…");
    }
}
