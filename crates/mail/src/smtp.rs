use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::credentials::ResolvedSecret;
use crate::net::{LineConn, NetError, Security};
use crate::oauth::xoauth2_initial_response;

#[derive(Debug, thiserror::Error)]
pub enum SmtpError {
    #[error("{0}")]
    Protocol(String),
    #[error(transparent)]
    Net(#[from] NetError),
}

pub type SmtpResult<T> = Result<T, SmtpError>;

fn err<T>(msg: impl Into<String>) -> SmtpResult<T> {
    Err(SmtpError::Protocol(msg.into()))
}

/// Implicit TLS only on 465 (SMTPS); 25, 587 and 2525 start in plaintext and upgrade with STARTTLS.
pub fn security_for_port(port: u16) -> Security {
    if port == 465 { Security::Tls } else { Security::StartTls }
}

pub struct SmtpClient {
    conn: LineConn,
}

impl SmtpClient {
    pub async fn open(host: &str, port: u16, user: &str, secret: &ResolvedSecret) -> SmtpResult<Self> {
        Self::open_with(host, port, security_for_port(port), user, secret).await
    }

    pub(crate) async fn open_with(
        host: &str,
        port: u16,
        security: Security,
        user: &str,
        secret: &ResolvedSecret,
    ) -> SmtpResult<Self> {
        let conn = LineConn::connect(host, port, security).await?;
        let mut c = Self { conn };
        c.expect(220).await?;
        c.command("EHLO birdsong.local", 250).await?;
        if security == Security::StartTls && !c.conn.is_tls() {
            c.command("STARTTLS", 220).await?;
            c.conn.start_tls().await?;
            c.command("EHLO birdsong.local", 250).await?;
        }
        match secret {
            ResolvedSecret::Password(p) => c.auth_plain(user, p).await?,
            ResolvedSecret::AccessToken(t) => c.auth_xoauth2(user, t).await?,
        }
        Ok(c)
    }

    async fn auth_plain(&mut self, user: &str, password: &str) -> SmtpResult<()> {
        let mut payload = Vec::with_capacity(user.len() + password.len() + 2);
        payload.push(0);
        payload.extend_from_slice(user.as_bytes());
        payload.push(0);
        payload.extend_from_slice(password.as_bytes());
        self.command(&format!("AUTH PLAIN {}", STANDARD.encode(payload)), 235).await
    }

    async fn auth_xoauth2(&mut self, user: &str, token: &str) -> SmtpResult<()> {
        let credential = xoauth2_initial_response(user, token);
        self.conn.write(format!("AUTH XOAUTH2 {credential}\r\n").as_bytes()).await?;
        let reply = self.conn.read_line().await?;
        if reply.starts_with("334") {
            self.conn.write(b"\r\n").await?;
            let detail = self.conn.read_line().await?;
            return err(format!("OAuth sign-in was rejected: {detail}"));
        }
        if !reply.starts_with("235") {
            return err(format!("OAuth sign-in was rejected: {reply}"));
        }
        Ok(())
    }

    pub async fn deliver(&mut self, envelope_from: &str, recipients: &[String], message: &[u8]) -> SmtpResult<()> {
        if recipients.is_empty() {
            return err("no recipients");
        }
        check_address(envelope_from)?;
        self.command(&format!("MAIL FROM:<{envelope_from}>"), 250).await?;
        for r in recipients {
            check_address(r)?;
            self.command(&format!("RCPT TO:<{r}>"), 250).await?;
        }
        self.command("DATA", 354).await?;
        let mut data = dot_stuff(message);
        if !data.ends_with(b"\r\n") {
            data.extend_from_slice(b"\r\n");
        }
        data.extend_from_slice(b".\r\n");
        self.conn.write(&data).await?;
        self.expect(250).await?;
        Ok(())
    }

    pub async fn quit(mut self) {
        let _ = self.command("QUIT", 221).await;
        self.conn.close().await;
    }

    async fn command(&mut self, text: &str, code: u16) -> SmtpResult<()> {
        if text.contains(['\r', '\n']) {
            return err("refusing to send a command containing a line break");
        }
        self.conn.write(format!("{text}\r\n").as_bytes()).await?;
        self.expect(code).await.map(|_| ())
    }

    async fn expect(&mut self, code: u16) -> SmtpResult<String> {
        let mut lines: Vec<String> = Vec::new();
        loop {
            let line = self.conn.read_line().await?;
            let is_final = line.as_bytes().get(3) != Some(&b'-');
            lines.push(line);
            if lines.len() > 1000 {
                return err("server sent an endless reply");
            }
            if is_final {
                let status = lines.last().and_then(|l| l.get(..3)).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
                if status != code {
                    return err(format!("server said: {}", lines.join(" ")));
                }
                return Ok(lines.join("\n"));
            }
        }
    }
}

fn check_address(a: &str) -> SmtpResult<()> {
    if a.is_empty() || a.contains(['\r', '\n', '<', '>', ' ']) {
        return err(format!("\"{}\" is not a deliverable address", a.escape_debug()));
    }
    Ok(())
}

pub fn dot_stuff(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 64);
    let mut line_start = true;
    for &b in data {
        if line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        line_start = b == b'\n';
    }
    out
}

pub struct OutgoingMessage<'a> {
    pub from_name: &'a str,
    pub from_address: &'a str,
    pub to: &'a [String],
    pub cc: &'a [String],
    pub subject: &'a str,
    pub body: &'a str,
    pub in_reply_to: Option<&'a str>,
    pub references: &'a [String],
}

fn header_safe(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

pub fn encode_header_if_needed(text: &str) -> String {
    if text.is_ascii() { text.to_string() } else { format!("=?utf-8?B?{}?=", STANDARD.encode(text.as_bytes())) }
}

pub fn display_name(name: &str) -> String {
    let name = header_safe(name);
    if !name.is_ascii() {
        return encode_header_if_needed(&name);
    }
    if name.chars().any(|c| "()<>[]:;@\\,.\"".contains(c)) {
        return format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""));
    }
    name
}

pub fn quoted_printable(body: &str) -> String {
    const MAX: usize = 76;
    let mut out = String::with_capacity(body.len() + body.len() / 8);
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    for (i, line) in normalized.split('\n').enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        let bytes = line.as_bytes();
        let mut width = 0;
        for (j, &b) in bytes.iter().enumerate() {
            let last = j + 1 == bytes.len();
            let literal = (b == b' ' || b == b'\t') && !last || (b'!'..=b'~').contains(&b) && b != b'=';
            let token = if literal { char::from(b).to_string() } else { format!("={b:02X}") };
            let room = if last { MAX } else { MAX - 1 };
            if width + token.len() > room {
                out.push_str("=\r\n");
                width = 0;
            }
            out.push_str(&token);
            width += token.len();
        }
    }
    out
}

pub fn new_message_id() -> String {
    format!("<{}@birdsong.local>", uuid::Uuid::new_v4().to_string().to_uppercase())
}

/// `From: Name <addr>`, or `From: addr` when there is no name to show.
fn from_header(name: &str, address: &str) -> String {
    if name.trim().is_empty() {
        format!("From: {}", header_safe(address))
    } else {
        format!("From: {} <{}>", display_name(name), header_safe(address))
    }
}

pub fn build_message(m: &OutgoingMessage<'_>, date: chrono::DateTime<chrono::Local>, message_id: &str) -> Vec<u8> {
    let list = |v: &[String]| v.iter().map(|s| header_safe(s)).collect::<Vec<_>>().join(", ");
    let mut headers = vec![
        from_header(m.from_name, m.from_address),
        format!("To: {}", list(m.to)),
        format!("Subject: {}", encode_header_if_needed(&header_safe(m.subject))),
        format!("Date: {}", date.format("%a, %-d %b %Y %H:%M:%S %z")),
        format!("Message-ID: {}", header_safe(message_id)),
        "MIME-Version: 1.0".to_string(),
        "Content-Type: text/plain; charset=utf-8".to_string(),
        "Content-Transfer-Encoding: quoted-printable".to_string(),
    ];
    if !m.cc.is_empty() {
        headers.insert(2, format!("Cc: {}", list(m.cc)));
    }
    if let Some(r) = m.in_reply_to {
        headers.push(format!("In-Reply-To: {}", header_safe(r)));
    }
    if !m.references.is_empty() {
        headers.push(format!("References: {}", m.references.iter().map(|s| header_safe(s)).collect::<Vec<_>>().join(" ")));
    }
    let body = quoted_printable(m.body);
    format!("{}\r\n\r\n{body}", headers.join("\r\n")).into_bytes()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn only_port_465_is_implicit_tls() {
        assert_eq!(security_for_port(465), Security::Tls);
        for port in [25, 587, 2525] {
            assert_eq!(security_for_port(port), Security::StartTls, "port {port}");
        }
    }

    #[test]
    fn stuffing() {
        assert_eq!(dot_stuff(b".a\r\n.\r\nb.c\n."), b"..a\r\n..\r\nb.c\n..");
    }

    #[test]
    fn builds_reply() {
        let date = chrono::DateTime::parse_from_rfc3339("2026-11-03T10:05:09+00:00").unwrap().with_timezone(&chrono::Local);
        let to = vec!["a@example.test".to_string()];
        let cc = vec!["c@example.test".to_string()];
        let refs = vec!["<r1@x.test>".to_string(), "<r2@x.test>".to_string()];
        let m = OutgoingMessage {
            from_name: "Zoë",
            from_address: "me@example.test",
            to: &to,
            cc: &cc,
            subject: "Re: Plan\r\nBcc: evil@example.test",
            body: "line1\nline2\r\nline3",
            in_reply_to: Some("<r2@x.test>"),
            references: &refs,
        };
        let raw = String::from_utf8(build_message(&m, date, "<id@birdsong.local>")).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let lines: Vec<&str> = head.split("\r\n").collect();
        assert_eq!(lines[0], "From: =?utf-8?B?Wm/Dqw==?= <me@example.test>");
        assert_eq!(lines[1], "To: a@example.test");
        assert_eq!(lines[2], "Cc: c@example.test");
        assert_eq!(lines[3], "Subject: Re: Plan  Bcc: evil@example.test");
        assert!(lines[4].starts_with("Date: "));
        assert_eq!(lines[5], "Message-ID: <id@birdsong.local>");
        assert_eq!(lines[9], "In-Reply-To: <r2@x.test>");
        assert_eq!(lines[10], "References: <r1@x.test> <r2@x.test>");
        assert_eq!(body, "line1\r\nline2\r\nline3");
        assert!(head.contains("Content-Transfer-Encoding: quoted-printable"));
        let parsed = crate::mime::parse(raw.as_bytes());
        assert_eq!(crate::mime::thread_key(&parsed), "<r1@x.test>");
    }

    #[test]
    fn an_empty_from_name_leaves_just_the_address() {
        assert_eq!(super::from_header("", "a@example.test"), "From: a@example.test");
        assert_eq!(super::from_header("  ", "a@example.test"), "From: a@example.test");
        assert_eq!(super::from_header("Ana Ruiz", "a@example.test"), "From: Ana Ruiz <a@example.test>");
    }

    #[test]
    fn display_names_with_specials_are_quoted() {
        assert_eq!(display_name("Me Example"), "Me Example");
        assert_eq!(display_name("Li, Sheng"), "\"Li, Sheng\"");
        assert_eq!(display_name(r#"A "B" \ C."#), r#""A \"B\" \\ C.""#);
        assert_eq!(display_name("Zoë, Q"), "=?utf-8?B?Wm/DqywgUQ==?=");
        let raw = format!("From: {} <a@example.test>\r\n\r\nx", display_name("Li, Sheng"));
        let from = crate::mime::parse(raw.as_bytes()).addresses("from");
        assert_eq!(from.len(), 1);
        assert_eq!(from[0].display_name(), "Li, Sheng");
    }

    #[test]
    fn body_is_quoted_printable_with_short_lines() {
        let long = format!("{}ü end", "word ".repeat(400));
        let body = format!("{long}\n=equals and trailing space \nclosing\t");
        let encoded = quoted_printable(&body);
        assert!(encoded.split("\r\n").all(|l| l.len() <= 76), "{encoded}");
        assert!(encoded.is_ascii());
        assert!(encoded.contains("=3Dequals"));
        assert!(encoded.contains("space=20\r\n"));
        assert!(encoded.ends_with("closing=09"));
        let date = chrono::DateTime::parse_from_rfc3339("2026-11-03T10:05:09+00:00").unwrap().with_timezone(&chrono::Local);
        let to = vec!["a@example.test".to_string()];
        let m = OutgoingMessage {
            from_name: "Me",
            from_address: "me@example.test",
            to: &to,
            cc: &[],
            subject: "s",
            body: &body,
            in_reply_to: None,
            references: &[],
        };
        let parsed = crate::mime::parse(&build_message(&m, date, "<id@birdsong.local>"));
        assert_eq!(parsed.text.replace("\r\n", "\n"), body.trim());
    }
}
