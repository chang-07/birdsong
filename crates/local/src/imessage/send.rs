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

pub const SEND_FILE_SCRIPT: &str = "on run argv\n    tell application \"Messages\" to send (POSIX file (item 1 of argv)) to chat id (item 2 of argv)\nend run";

pub async fn send_imessage(text: &str, chat_guid: &str) -> anyhow::Result<()> {
    run_send(SEND_SCRIPT, text, chat_guid).await
}

pub async fn send_imessage_file(path: &std::path::Path, chat_guid: &str) -> anyhow::Result<()> {
    let staged = stage(path).await?;
    run_send(SEND_FILE_SCRIPT, &staged.to_string_lossy(), chat_guid).await
}

async fn stage(path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    let dir = dirs::picture_dir().ok_or_else(|| anyhow::anyhow!("no Pictures folder"))?.join("Birdsong");
    tokio::fs::create_dir_all(&dir).await?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let target = dir.join(format!("{}-{name}", uuid::Uuid::new_v4().simple()));
    tokio::fs::copy(path, &target).await?;
    Ok(target)
}

async fn run_send(script: &str, arg: &str, chat_guid: &str) -> anyhow::Result<()> {
    if !messages_running() {
        bail!("Messages is not running; open it, then approve again");
    }
    let out = tokio::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .arg(arg)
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
