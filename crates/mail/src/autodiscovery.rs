use std::time::Duration;

use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MailServerSettings {
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
    pub username: String,
    pub display_name: String,
    pub requires_app_password: bool,
    pub supports_oauth: bool,
    pub sending_unavailable_reason: Option<String>,
}

impl MailServerSettings {
    fn new(imap_host: &str, address: &str) -> Self {
        Self {
            imap_host: imap_host.into(),
            imap_port: 993,
            smtp_host: None,
            smtp_port: None,
            username: address.into(),
            display_name: local_part(address),
            requires_app_password: false,
            supports_oauth: false,
            sending_unavailable_reason: None,
        }
    }

    fn smtp(mut self, host: &str, port: u16) -> Self {
        self.smtp_host = Some(host.into());
        self.smtp_port = Some(port);
        self
    }
}

pub fn domain(address: &str) -> String {
    address.rsplit('@').next().unwrap_or_default().to_lowercase()
}

fn local_part(address: &str) -> String {
    address.split('@').next().unwrap_or_default().to_string()
}

/// The Swift table, except that iCloud and Outlook keep SMTP: STARTTLS on 587
/// works in this port, so they are no longer flagged read-only.
pub fn built_in(address: &str) -> Option<MailServerSettings> {
    let s = |host: &str| MailServerSettings::new(host, address);
    let settings = match domain(address).as_str() {
        "gmail.com" | "googlemail.com" => MailServerSettings {
            requires_app_password: true,
            supports_oauth: true,
            ..s("imap.gmail.com").smtp("smtp.gmail.com", 465)
        },
        "icloud.com" | "me.com" | "mac.com" => {
            MailServerSettings { requires_app_password: true, ..s("imap.mail.me.com").smtp("smtp.mail.me.com", 587) }
        }
        "fastmail.com" | "fastmail.fm" => {
            MailServerSettings { requires_app_password: true, ..s("imap.fastmail.com").smtp("smtp.fastmail.com", 465) }
        }
        "outlook.com" | "hotmail.com" | "live.com" => MailServerSettings {
            requires_app_password: true,
            ..s("outlook.office365.com").smtp("smtp-mail.outlook.com", 587)
        },
        "yahoo.com" => {
            MailServerSettings { requires_app_password: true, ..s("imap.mail.yahoo.com").smtp("smtp.mail.yahoo.com", 465) }
        }
        "proton.me" | "protonmail.com" => MailServerSettings {
            imap_port: 1143,
            sending_unavailable_reason: Some(
                "Proton Mail only speaks IMAP through its local Bridge application, which must be installed and running."
                    .into(),
            ),
            ..s("127.0.0.1").smtp("127.0.0.1", 1025)
        },
        _ => return None,
    };
    Some(settings)
}

pub const ISPDB_BASE: &str = "https://autoconfig.thunderbird.net/v1.1/";

pub async fn lookup_ispdb(address: &str, base: &str) -> Option<MailServerSettings> {
    let d = domain(address);
    if d.is_empty() || !d.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '-') {
        return None;
    }
    let client = reqwest::Client::builder().timeout(Duration::from_secs(8)).build().ok()?;
    let resp = client.get(format!("{base}{d}")).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    parse_autoconfig(&bytes, address)
}

struct Discovered {
    host: String,
    port: u16,
    socket_type: String,
    username: Option<String>,
}

pub fn parse_autoconfig(data: &[u8], address: &str) -> Option<MailServerSettings> {
    let xml = String::from_utf8_lossy(data);
    let imap = server(&xml, "imap")?;
    let smtp = server(&xml, "smtp");

    let usable = |s: &Discovered| {
        let t = s.socket_type.to_lowercase();
        t == "ssl" || (t == "starttls" && s.port == 587)
    };
    let reason = smtp.as_ref().filter(|s| !usable(s)).map(|s| {
        format!(
            "This provider offers SMTP over {} on port {}, which Birdsong does not support yet. The account will be read-only.",
            s.socket_type, s.port
        )
    });
    let smtp = smtp.filter(usable);
    Some(MailServerSettings {
        imap_host: imap.host,
        imap_port: imap.port,
        smtp_host: smtp.as_ref().map(|s| s.host.clone()),
        smtp_port: smtp.as_ref().map(|s| s.port),
        username: resolve_username(imap.username.as_deref(), address),
        display_name: local_part(address),
        requires_app_password: false,
        supports_oauth: false,
        sending_unavailable_reason: reason,
    })
}

fn server(xml: &str, kind: &str) -> Option<Discovered> {
    let tag = if kind == "imap" { "incomingServer" } else { "outgoingServer" };
    let re = Regex::new(&format!(r#"<{tag}[^>]*type="{kind}"[^>]*>"#)).ok()?;
    let open = re.find(xml)?;
    let rest = xml.get(open.end()..)?;
    let block = rest.get(..rest.find(&format!("</{tag}>"))?)?;
    let host = element("hostname", block)?;
    let port = element("port", block)?.parse::<u16>().ok().filter(|p| *p != 0)?;
    Some(Discovered {
        host,
        port,
        socket_type: element("socketType", block).unwrap_or_else(|| "SSL".into()),
        username: element("username", block),
    })
}

fn element(name: &str, xml: &str) -> Option<String> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let rest = xml.get(start..)?;
    let end = rest.find(&format!("</{name}>"))?;
    Some(rest.get(..end)?.trim().to_string())
}

pub fn resolve_username(template: Option<&str>, address: &str) -> String {
    match template {
        None => address.to_string(),
        Some(t) => t.replace("%EMAILADDRESS%", address).replace("%EMAILLOCALPART%", &local_part(address)),
    }
}

pub async fn settings(address: &str) -> MailServerSettings {
    settings_with_base(address, ISPDB_BASE).await
}

pub async fn settings_with_base(address: &str, ispdb_base: &str) -> MailServerSettings {
    if let Some(known) = built_in(address) {
        return known;
    }
    if let Some(found) = lookup_ispdb(address, ispdb_base).await {
        return found;
    }
    let d = domain(address);
    MailServerSettings::new(&format!("imap.{d}"), address).smtp(&format!("smtp.{d}"), 465)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0"?>
<clientConfig version="1.1"><emailProvider id="example.test">
  <incomingServer type="pop3"><hostname>pop.example.test</hostname><port>995</port></incomingServer>
  <incomingServer type="imap">
    <hostname> imap.example.test </hostname><port>993</port><socketType>SSL</socketType>
    <username>%EMAILLOCALPART%</username>
  </incomingServer>
  <outgoingServer type="smtp"><hostname>smtp.example.test</hostname><port>25</port>
    <socketType>STARTTLS</socketType></outgoingServer>
</emailProvider></clientConfig>"#;

    #[test]
    fn autoconfig() {
        let s = parse_autoconfig(XML.as_bytes(), "pat@example.test").unwrap();
        assert_eq!(s.imap_host, "imap.example.test");
        assert_eq!(s.imap_port, 993);
        assert_eq!(s.username, "pat");
        assert_eq!(s.smtp_host, None);
        assert!(s.sending_unavailable_reason.unwrap().contains("port 25"));
        let ok = XML.replace("<port>25</port>", "<port>587</port>");
        let s = parse_autoconfig(ok.as_bytes(), "pat@example.test").unwrap();
        assert_eq!(s.smtp_host.as_deref(), Some("smtp.example.test"));
        assert_eq!(s.smtp_port, Some(587));
        assert!(parse_autoconfig(b"<junk", "a@b").is_none());
        let bad_port = XML.replace("<port>993</port>", "<port>99999</port>");
        assert!(parse_autoconfig(bad_port.as_bytes(), "a@b").is_none());
    }

    #[test]
    fn table() {
        assert_eq!(built_in("x@GMAIL.com").unwrap().imap_host, "imap.gmail.com");
        assert_eq!(built_in("x@proton.me").unwrap().imap_port, 1143);
        assert!(built_in("x@example.test").is_none());
        assert_eq!(domain("no-at-sign"), "no-at-sign");
    }

    #[tokio::test]
    async fn falls_back_to_convention() {
        let s = settings_with_base("pat@example.test", "http://127.0.0.1:1/").await;
        assert_eq!(s.imap_host, "imap.example.test");
        assert_eq!(s.smtp_host.as_deref(), Some("smtp.example.test"));
    }
}
