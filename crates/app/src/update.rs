//! Update check. At launch (at most once a day) and from "Check for Updates…",
//! Birdsong asks GitHub for the latest release and compares its tag with the running
//! version. When it is newer, a dialog offers to open the release page. Nothing is
//! downloaded or installed by the app. Network errors are silent for the launch check.
//!
//! The only request is a GET to api.github.com; it carries no account or message data.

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

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub url: String,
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
    defaults::set_last_check(now);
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
    let task = rt.spawn(fetch_latest());
    cx.spawn(async move |cx: &mut AsyncApp| {
        let result = task.await.unwrap_or_else(|e| Err(e.to_string()));
        cx.update(|cx| report(result, manual, cx));
    })
    .detach();
}

fn report(result: Result<Release, String>, manual: bool, cx: &mut App) {
    let current = current_version();
    match result {
        Err(e) => {
            tracing::info!("update check failed: {e}");
            if manual {
                prompt(cx, "Couldn't check for updates", "GitHub could not be reached. Try again later.", None);
            }
        }
        Ok(rel) if is_newer(&rel.version, &current) => {
            if cx.has_global::<Updates>() {
                cx.global_mut::<Updates>().available = Some(rel.clone());
            }
            if manual || defaults::notified() != rel.version {
                defaults::set_notified(&rel.version);
                let title = format!("Birdsong {} is available", rel.version.trim_start_matches(['v', 'V']));
                let detail = format!("You have {current}. Download the new version from GitHub, then replace the app in Applications.");
                prompt(cx, &title, &detail, Some(rel.url));
            }
            cx.refresh_windows();
        }
        Ok(_) => {
            if manual {
                prompt(cx, "Birdsong is up to date", &format!("Version {current} is the latest."), None);
            }
        }
    }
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

async fn fetch_latest() -> Result<Release, String> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("Birdsong/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(LATEST_API)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let rel: GithubRelease = resp.json().await.map_err(|e| e.to_string())?;
    if rel.draft || rel.prerelease {
        return Err("latest release is a draft or pre-release".into());
    }
    Ok(Release { url: release_url(rel.html_url.as_deref()), version: rel.tag_name })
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
}
