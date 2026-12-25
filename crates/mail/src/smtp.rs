use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::credentials::ResolvedSecret;
use crate::net::{LineConn, NetError, Security};
use crate::oauth::xoauth2_initial_response;

#[derive(Debug, thiserror::Error)]
pub enum SmtpError {
    #[error("{0}")]
    Protocol(String),
    /// The server refused the OAuth access token.
    #[error("OAuth sign-in was rejected: {0}")]
    AuthRejected(String),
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
        let mut ehlo = c.command_reply("EHLO birdsong.local", 250).await?;
        if security == Security::StartTls && !c.conn.is_tls() {
            c.command("STARTTLS", 220).await?;
            c.conn.start_tls().await?;
            ehlo = c.command_reply("EHLO birdsong.local", 250).await?;
        }
        match secret {
            ResolvedSecret::Password(p) => match password_mechanism(&ehlo) {
                PasswordAuth::Plain => c.auth_plain(user, p).await?,
                PasswordAuth::Login => c.auth_login(user, p).await?,
            },
            ResolvedSecret::AccessToken(t) => c.auth_xoauth2(user, t).await?,
        }
        Ok(c)
    }

    /// AUTH LOGIN (draft-murchison-sasl-login): the user name and the password each
    /// go base64-encoded in reply to a 334 prompt.
    async fn auth_login(&mut self, user: &str, password: &str) -> SmtpResult<()> {
        self.command("AUTH LOGIN", 334).await?;
        self.command(&STANDARD.encode(user.as_bytes()), 334).await?;
        self.command(&STANDARD.encode(password.as_bytes()), 235).await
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
            return Err(SmtpError::AuthRejected(detail));
        }
        if !reply.starts_with("235") {
            return Err(SmtpError::AuthRejected(reply));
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
        self.command_reply(text, code).await.map(|_| ())
    }

    async fn command_reply(&mut self, text: &str, code: u16) -> SmtpResult<String> {
        if text.contains(['\r', '\n']) {
            return err("refusing to send a command containing a line break");
        }
        self.conn.write(format!("{text}\r\n").as_bytes()).await?;
        self.expect(code).await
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasswordAuth {
    Plain,
    Login,
}

/// The SASL mechanisms an EHLO reply lists on its `AUTH` (or old-style `AUTH=`) lines.
fn auth_mechanisms(ehlo: &str) -> Vec<String> {
    ehlo.lines()
        .filter_map(|l| l.get(4..))
        .filter_map(|l| {
            let upper = l.trim().to_ascii_uppercase();
            upper.strip_prefix("AUTH ").or_else(|| upper.strip_prefix("AUTH=")).map(str::to_string)
        })
        .flat_map(|rest| rest.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect()
}

/// PLAIN unless the server lists mechanisms and LOGIN is there without PLAIN. A server
/// that lists none still gets PLAIN, as before.
fn password_mechanism(ehlo: &str) -> PasswordAuth {
    let mechs = auth_mechanisms(ehlo);
    if !mechs.iter().any(|m| m == "PLAIN") && mechs.iter().any(|m| m == "LOGIN") {
        PasswordAuth::Login
    } else {
        PasswordAuth::Plain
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

/// Longest encoded-word RFC 2047 allows.
const MAX_ENCODED_WORD: usize = 75;
/// Line length RFC 5322 asks header lines to stay within.
const FOLD_AT: usize = 78;

/// ASCII text unchanged; other text as RFC 2047 `B` encoded-words of at most 75 chars
/// each, split only between UTF-8 characters and separated by spaces (which decoders
/// drop between adjacent encoded-words, and where [`fold_header`] may break the line).
pub fn encode_header_if_needed(text: &str) -> String {
    encode_words(text, MAX_ENCODED_WORD)
}

/// Like [`encode_header_if_needed`], but the first word is at most `first_max` chars, so
/// it fits on the line after a field name such as `Subject: `.
fn encode_words(text: &str, first_max: usize) -> String {
    if text.is_ascii() {
        return text.to_string();
    }
    const PREFIX: &str = "=?utf-8?B?";
    const SUFFIX: &str = "?=";
    // Base64 room in one word, in whole 4-char groups, and the bytes that fill it.
    // At least one group, so even a 4-byte character always fits.
    let room = |max: usize| (max.saturating_sub(PREFIX.len() + SUFFIX.len()) / 4).max(2) * 3;
    let mut max_bytes = room(first_max.min(MAX_ENCODED_WORD));
    let mut words: Vec<String> = Vec::new();
    let mut chunk_start = 0;
    let mut chunk_end = 0;
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        if end - chunk_start > max_bytes && chunk_end > chunk_start {
            max_bytes = room(MAX_ENCODED_WORD);
            words.push(text.get(chunk_start..chunk_end).unwrap_or_default().to_string());
            chunk_start = chunk_end;
        }
        chunk_end = end;
    }
    if chunk_end > chunk_start {
        words.push(text.get(chunk_start..chunk_end).unwrap_or_default().to_string());
    }
    words.iter().map(|w| format!("{PREFIX}{}{SUFFIX}", STANDARD.encode(w.as_bytes()))).collect::<Vec<_>>().join(" ")
}

/// Folds one header line (RFC 5322 2.2.3) by putting CRLF before a space, so each line
/// stays within 78 chars where the text allows. It never breaks inside a quoted string
/// or right after the field name; a single word longer than the limit stays whole.
pub fn fold_header(line: &str) -> String {
    let mut pieces: Vec<&str> = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ' ' if !in_quotes && i > start => {
                pieces.push(line.get(start..i).unwrap_or_default());
                start = i;
            }
            _ => {}
        }
    }
    pieces.push(line.get(start..).unwrap_or_default());
    let mut out = String::with_capacity(line.len() + line.len() / FOLD_AT * 2);
    let mut width = 0;
    for (n, piece) in pieces.iter().enumerate() {
        // Keep the first word with the field name.
        if n > 1 && width + piece.len() > FOLD_AT {
            out.push_str("\r\n");
            width = 0;
        }
        out.push_str(piece);
        width += piece.len();
    }
    out
}

pub fn display_name(name: &str) -> String {
    display_name_after(name, MAX_ENCODED_WORD)
}

fn display_name_after(name: &str, first_max: usize) -> String {
    let name = header_safe(name);
    if !name.is_ascii() {
        return encode_words(&name, first_max);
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

/// A fresh Message-ID on the sender's own domain (the part after `@` in `from_address`),
/// or `birdsong.local` when the address has none.
pub fn new_message_id(from_address: &str) -> String {
    let domain = from_address
        .rsplit_once('@')
        .map(|(_, d)| d.trim().trim_end_matches('>'))
        .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')))
        .unwrap_or("birdsong.local");
    format!("<{}@{}>", uuid::Uuid::new_v4().to_string().to_uppercase(), domain.to_ascii_lowercase())
}

/// `From: Name <addr>`, or `From: addr` when there is no name to show.
fn from_header(name: &str, address: &str) -> String {
    if name.trim().is_empty() {
        format!("From: {}", header_safe(address))
    } else {
        format!("From: {} <{}>", display_name_after(name, FOLD_AT - "From: ".len()), header_safe(address))
    }
}

pub fn build_message(m: &OutgoingMessage<'_>, date: chrono::DateTime<chrono::Local>, message_id: &str) -> Vec<u8> {
    let list = |v: &[String]| v.iter().map(|s| header_safe(s)).collect::<Vec<_>>().join(", ");
    let mut headers = vec![
        from_header(m.from_name, m.from_address),
        format!("To: {}", list(m.to)),
        format!("Subject: {}", encode_words(&header_safe(m.subject), FOLD_AT - "Subject: ".len())),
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
    let headers: Vec<String> = headers.iter().map(|h| fold_header(h)).collect();
    format!("{}\r\n\r\n{body}", headers.join("\r\n")).into_bytes()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn long_non_ascii_subjects_split_into_short_encoded_words() {
        let subject = "会議の議事録と来週の予定についてのご連絡です。添付資料をご確認ください。🙂 よろしくお願いします";
        let encoded = encode_header_if_needed(subject);
        let words: Vec<&str> = encoded.split(' ').collect();
        assert!(words.len() > 1, "{encoded}");
        for w in &words {
            assert!(w.len() <= MAX_ENCODED_WORD, "{w}");
            assert!(w.starts_with("=?utf-8?B?") && w.ends_with("?="));
            let payload = w.trim_start_matches("=?utf-8?B?").trim_end_matches("?=");
            let bytes = STANDARD.decode(payload).unwrap();
            assert!(String::from_utf8(bytes).is_ok(), "a word split a UTF-8 sequence: {w}");
        }
        assert_eq!(crate::mime::decode_encoded_words(&encoded), subject);
        assert_eq!(encode_header_if_needed("plain"), "plain");
    }

    #[test]
    fn headers_fold_at_78_and_round_trip() {
        let date = chrono::DateTime::parse_from_rfc3339("2026-11-03T10:05:09+00:00").unwrap().with_timezone(&chrono::Local);
        let to: Vec<String> = (0..8).map(|i| format!("person{i}@example.test")).collect();
        let refs: Vec<String> = (0..6).map(|i| format!("<reference-{i}-abcdef@example.test>")).collect();
        let subject = "Ünïcödé subject that is long enough to need several encoded words — with ümlauts";
        let name = "Zoë Ångström-Llewelyn de la Cruz y Montoya, Directora de Comunicación";
        let m = OutgoingMessage {
            from_name: name,
            from_address: "me@example.test",
            to: &to,
            cc: &[],
            subject,
            body: "hi",
            in_reply_to: Some("<reference-5-abcdef@example.test>"),
            references: &refs,
        };
        let raw = build_message(&m, date, "<id@example.test>");
        let text = String::from_utf8(raw.clone()).unwrap();
        let (head, _) = text.split_once("\r\n\r\n").unwrap();
        assert!(head.split("\r\n").all(|l| l.len() <= FOLD_AT), "{head}");
        assert!(head.contains("\r\n "), "nothing was folded: {head}");
        let parsed = crate::mime::parse(&raw);
        assert_eq!(parsed.subject().as_deref(), Some(subject));
        assert_eq!(parsed.from().unwrap().display_name(), name);
        assert_eq!(parsed.addresses("to").len(), 8);
        assert_eq!(parsed.references(), refs);
        assert_eq!(crate::mime::thread_key(&parsed), "<reference-0-abcdef@example.test>");
    }

    #[test]
    fn folding_keeps_quoted_strings_and_the_first_word() {
        let long = format!("To: \"{}\" <a@example.test>", "Very Long Quoted Name ".repeat(5));
        let folded = fold_header(&long);
        let quoted = folded.split('"').nth(1).unwrap();
        assert!(!quoted.contains("\r\n"), "folded inside quotes: {folded}");
        assert!(folded.ends_with("\"\r\n <a@example.test>"), "{folded}");
        let one = format!("Subject: {}", "x".repeat(100));
        assert_eq!(fold_header(&one), one);
        assert_eq!(fold_header("Subject: short"), "Subject: short");
    }

    #[test]
    fn message_ids_use_the_sender_domain() {
        let id = new_message_id("Me@Example.Test");
        assert!(id.starts_with('<') && id.ends_with("@example.test>"), "{id}");
        assert!(new_message_id("nobody").ends_with("@birdsong.local>"));
        assert!(new_message_id("x@").ends_with("@birdsong.local>"));
        assert!(new_message_id("x@bad domain").ends_with("@birdsong.local>"));
    }

    #[test]
    fn login_is_used_only_when_plain_is_missing() {
        let plain = "250-mail.example.test\n250-AUTH LOGIN PLAIN\n250 SIZE 1000";
        assert_eq!(password_mechanism(plain), PasswordAuth::Plain);
        let login = "250-mail.example.test\n250-AUTH=LOGIN\n250 AUTH LOGIN CRAM-MD5";
        assert_eq!(auth_mechanisms(login), vec!["LOGIN", "LOGIN", "CRAM-MD5"]);
        assert_eq!(password_mechanism(login), PasswordAuth::Login);
        assert_eq!(password_mechanism("250-x\n250 SIZE 1"), PasswordAuth::Plain);
        assert_eq!(password_mechanism("250-x\n250 auth login"), PasswordAuth::Login);
    }

    #[tokio::test]
    async fn auth_login_exchange() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = sock.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut seen = Vec::new();
            w.write_all(b"220 hi\r\n").await.unwrap();
            while let Ok(Some(line)) = lines.next_line().await {
                seen.push(line.clone());
                let reply: &[u8] = match line.as_str() {
                    l if l.starts_with("EHLO") => b"250-hi\r\n250 AUTH LOGIN\r\n",
                    "AUTH LOGIN" => b"334 VXNlcm5hbWU6\r\n",
                    "bWVAZXhhbXBsZS50ZXN0" => b"334 UGFzc3dvcmQ6\r\n",
                    "cHc=" => b"235 ok\r\n",
                    _ => b"535 no\r\n",
                };
                w.write_all(reply).await.unwrap();
                if reply.starts_with(b"235") || reply.starts_with(b"535") {
                    break;
                }
            }
            seen
        });
        let secret = ResolvedSecret::Password("pw".into());
        let client = SmtpClient::open_with("127.0.0.1", port, Security::Plain, "me@example.test", &secret).await;
        assert!(client.is_ok(), "{:?}", client.err());
        let seen = server.await.unwrap();
        assert!(seen.iter().any(|l| l == "AUTH LOGIN"));
        assert!(!seen.iter().any(|l| l.starts_with("AUTH PLAIN")));
    }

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
