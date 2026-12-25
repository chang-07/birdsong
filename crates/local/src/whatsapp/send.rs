//! Sending hands the message to WhatsApp for Mac; the person presses Send there.
//!
//! - A 1:1 chat whose phone number WhatsApp knows opens through
//!   `whatsapp://send?phone=…&text=…`, with the chat open and the text typed in.
//! - A group, or a contact with no known number, gets the text on the
//!   clipboard and WhatsApp in front, ready to paste.
//!
//! Birdsong never talks to WhatsApp's servers, so it never sends anything
//! WhatsApp did not send itself.

const BUNDLE_ID: &str = "net.whatsapp.WhatsApp";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandOff {
    /// Open this `whatsapp://` URL.
    Url(String),
    /// Put the text on the clipboard and bring WhatsApp to the front.
    Clipboard(String),
}

pub fn plan(phone: Option<&str>, text: &str) -> HandOff {
    match phone.filter(|p| !p.is_empty()) {
        Some(p) => HandOff::Url(format!("whatsapp://send?phone={p}&text={}", percent(text))),
        None => HandOff::Clipboard(text.to_string()),
    }
}

/// Percent-encodes everything but unreserved characters, so spaces become
/// `%20` (WhatsApp shows `+` literally) and line breaks survive.
pub fn percent(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub async fn hand_off(plan: HandOff) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    match plan {
        HandOff::Url(url) => {
            let status = Command::new("/usr/bin/open").arg(&url).status().await?;
            anyhow::ensure!(status.success(), "WhatsApp did not open. Is WhatsApp for Mac installed?");
        }
        HandOff::Clipboard(text) => {
            let mut child = Command::new("/usr/bin/pbcopy").stdin(std::process::Stdio::piped()).spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(text.as_bytes()).await?;
            }
            anyhow::ensure!(child.wait().await?.success(), "could not copy the message to the clipboard");
            let status = Command::new("/usr/bin/open").args(["-b", BUNDLE_ID]).status().await?;
            anyhow::ensure!(status.success(), "WhatsApp did not open. Is WhatsApp for Mac installed?");
        }
    }
    Ok(())
}
