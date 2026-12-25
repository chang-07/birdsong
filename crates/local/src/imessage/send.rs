use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::bail;

const MESSAGES_BUNDLE: &str = "com.apple.MobileSMS";
const STAGED_MAX_AGE: Duration = Duration::from_secs(24 * 3600);

pub const SEND_SCRIPT: &str = "on run argv\n    tell application \"Messages\" to send (item 1 of argv) to chat id (item 2 of argv)\nend run";

#[cfg(target_os = "macos")]
pub fn messages_running() -> bool {
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;
    let id = NSString::from_str(MESSAGES_BUNDLE);
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&id).count() > 0
}

#[cfg(not(target_os = "macos"))]
pub fn messages_running() -> bool {
    let _ = MESSAGES_BUNDLE;
    false
}

pub const SEND_FILE_SCRIPT: &str = "on run argv\n    set theFile to (POSIX file (item 1 of argv)) as alias\n    tell application \"Messages\" to send theFile to chat id (item 2 of argv)\n    delay (item 3 of argv as number)\nend run";

pub async fn send_imessage(text: &str, chat_guid: &str) -> anyhow::Result<()> {
    run_send(SEND_SCRIPT, text, chat_guid).await
}

pub async fn send_imessage_file(path: &Path, chat_guid: &str) -> anyhow::Result<()> {
    let dir = staging_dir()?;
    let old = dir.clone();
    let _ = tokio::task::spawn_blocking(move || prune_staged(&old, STAGED_MAX_AGE, SystemTime::now())).await;
    let staged = stage(&dir, path).await?;
    let size = tokio::fs::metadata(&staged).await.map(|m| m.len()).unwrap_or(0);
    let linger = upload_linger(size).to_string();
    let wait = SEND_TIMEOUT + Duration::from_secs(upload_linger(size));
    run_script(SEND_FILE_SCRIPT, &[&staged.to_string_lossy(), chat_guid, &linger], wait).await
}

/// How long a send may wait for Messages. An unanswered Automation consent
/// dialog blocks osascript; without a limit the draft would stay "sending" forever.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// osascript's error when macOS has not allowed Birdsong to control the app.
const NOT_AUTHORIZED: &str = "-1743";

/// Turns osascript's error output into a message a person can act on.
pub(crate) fn explain_failure(stderr: &str) -> String {
    if stderr.contains(NOT_AUTHORIZED) {
        "Allow Birdsong to control Messages in System Settings › Privacy & Security › Automation, then retry.".to_string()
    } else {
        format!("Messages refused the send: {}", stderr.trim())
    }
}

pub(crate) fn timeout_message(wait: Duration) -> String {
    format!(
        "Messages did not answer in {} seconds. If macOS asks to let Birdsong control Messages, allow it in System Settings › Privacy & Security › Automation. Check the chat before you retry: the message may have gone out.",
        wait.as_secs()
    )
}

pub fn upload_linger(bytes: u64) -> u64 {
    (2 + bytes / 5_000_000).min(10)
}

fn staging_dir() -> anyhow::Result<PathBuf> {
    Ok(dirs::picture_dir().ok_or_else(|| anyhow::anyhow!("no Pictures folder"))?.join("Birdsong"))
}

pub(crate) fn prune_staged(dir: &Path, max_age: Duration, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let stale = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age > max_age);
        if meta.is_file() && stale && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

async fn stage(dir: &Path, path: &Path) -> anyhow::Result<PathBuf> {
    tokio::fs::create_dir_all(dir).await?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let target = dir.join(format!("{}-{name}", uuid::Uuid::new_v4().simple()));
    tokio::fs::copy(path, &target).await?;
    let copy = tokio::fs::OpenOptions::new().write(true).open(&target).await?;
    copy.into_std().await.set_modified(SystemTime::now())?;
    Ok(target)
}

/// Builds the osascript argv. The `--` stops osascript parsing user text (a body
/// like "-hello") as one of its own options.
pub(crate) fn osascript_argv(script: &str, args: &[&str]) -> Vec<String> {
    let mut argv = vec!["-e".to_string(), script.to_string(), "--".to_string()];
    argv.extend(args.iter().map(|a| (*a).to_string()));
    argv
}

async fn run_send(script: &str, arg: &str, chat_guid: &str) -> anyhow::Result<()> {
    run_script(script, &[arg, chat_guid], SEND_TIMEOUT).await
}

async fn run_script(script: &str, args: &[&str], wait: Duration) -> anyhow::Result<()> {
    if !messages_running() {
        bail!("Messages is not running. Open Messages, then retry.");
    }
    let run = tokio::process::Command::new("/usr/bin/osascript")
        .args(osascript_argv(script, args))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        // On timeout the future is dropped; this stops osascript with it.
        .kill_on_drop(true)
        .output();
    let Ok(out) = tokio::time::timeout(wait, run).await else { bail!("{}", timeout_message(wait)) };
    let out = out?;
    if !out.status.success() {
        bail!("{}", explain_failure(&String::from_utf8_lossy(&out.stderr)));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing)]
mod argv_tests {
    use super::*;

    #[test]
    fn double_dash_precedes_user_arguments() {
        let argv = osascript_argv(SEND_SCRIPT, &["-hello", "iMessage;-;+15550100"]);
        let dd = argv.iter().position(|a| a == "--").expect("has --");
        let body = argv.iter().position(|a| a == "-hello").expect("has body");
        assert_eq!(argv[0], "-e");
        assert!(dd < body);
        assert_eq!(dd, 2);
    }

    #[test]
    fn automation_denied_gets_a_plain_message() {
        let denied = "execution error: Not authorized to send Apple events to Messages. (-1743)";
        assert!(explain_failure(denied).starts_with("Allow Birdsong to control Messages in System Settings › Privacy & Security › Automation"));
        assert_eq!(explain_failure("boom (-1708)\n"), "Messages refused the send: boom (-1708)");
        assert!(timeout_message(SEND_TIMEOUT).starts_with("Messages did not answer in 30 seconds"));
    }
}
