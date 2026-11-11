use anyhow::bail;

const MESSAGES_BUNDLE: &str = "com.apple.MobileSMS";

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

pub async fn send_imessage(text: &str, chat_guid: &str) -> anyhow::Result<()> {
    if !messages_running() {
        bail!("Messages is not running; open it, then approve again");
    }
    let out = tokio::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(SEND_SCRIPT)
        .arg(text)
        .arg(chat_guid)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .await?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr);
        bail!("Messages refused the send: {}", detail.trim());
    }
    Ok(())
}
