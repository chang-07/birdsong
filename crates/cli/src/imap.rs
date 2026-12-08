//! Blocking facade over the mail crate's IMAP client. The protocol code lives in
//! `birdsong_mail::imap`; this only adapts it to the CLI's sync, i64-uid shape.

use birdsong_mail::imap::{ImapClient as Inner, ImapLine};
use birdsong_mail::net::Security;

use crate::error::{CliError, Res};
use crate::rt::block_on;

#[derive(Debug, Clone)]
pub struct FetchedMessage {
    pub uid: i64,
    pub flags: Vec<String>,
    pub source: Vec<u8>,
}

pub struct ImapClient {
    inner: Inner,
    pub exists: i64,
}

impl ImapClient {
    /// `tls: false` is plain text, for loopback test servers only (the caller gates it).
    pub fn connect(host: &str, port: u16, tls: bool) -> Res<Self> {
        let security = if tls { Security::Tls } else { Security::Plain };
        let inner = block_on(Inner::connect(host, port, security))??;
        Ok(Self { inner, exists: 0 })
    }

    pub fn login(&mut self, user: &str, password: &str) -> Res<()> {
        Ok(block_on(self.inner.login(user, password))??)
    }

    pub fn authenticate_oauth(&mut self, user: &str, token: &str) -> Res<()> {
        Ok(block_on(self.inner.authenticate_oauth(user, token))??)
    }

    pub fn select(&mut self, mailbox: &str) -> Res<()> {
        block_on(self.inner.select(mailbox))??;
        self.exists = i64::from(self.inner.exists);
        Ok(())
    }

    pub fn fetch(&mut self, range: &str, by_uid: bool) -> Res<Vec<FetchedMessage>> {
        let fetched = block_on(self.inner.fetch(range, by_uid))??;
        Ok(fetched.into_iter().map(|m| FetchedMessage { uid: i64::from(m.uid), flags: m.flags, source: m.source }).collect())
    }

    pub fn uid_search(&mut self, criteria: &str) -> Res<Vec<i64>> {
        let uids = block_on(self.inner.uid_search(criteria))??;
        Ok(uids.into_iter().map(i64::from).collect())
    }

    pub fn peek(&mut self, range: &str, by_uid: bool) -> Res<Vec<Peeked>> {
        let cmd = format!(
            "{}FETCH {range} (UID FLAGS RFC822.SIZE BODY.PEEK[HEADER.FIELDS ({PEEK_HEADERS})] BODY.PEEK[TEXT]<0.{PEEK_BYTES}>)",
            if by_uid { "UID " } else { "" }
        );
        let r = block_on(self.inner.execute(&cmd))??;
        if !r.is_ok() {
            return Err(CliError(format!("fetch failed: {}", r.text)));
        }
        Ok(r.untagged.into_iter().filter_map(parse_peek).collect())
    }

    pub fn search_message_id(&mut self, mid: &str) -> Res<Vec<i64>> {
        let uids = block_on(self.inner.search_message_id(mid))??;
        Ok(uids.into_iter().map(i64::from).collect())
    }

    pub fn logout(mut self) {
        let _ = block_on(self.inner.logout());
    }
}

pub const PEEK_BYTES: usize = 32 * 1024;
const PEEK_HEADERS: &str = "FROM SUBJECT DATE MESSAGE-ID MIME-VERSION CONTENT-TYPE CONTENT-TRANSFER-ENCODING";

#[derive(Debug, Clone, Default)]
pub struct Peeked {
    pub uid: i64,
    pub flags: Vec<String>,
    pub size: Option<usize>,
    pub header: Vec<u8>,
    pub text: Vec<u8>,
}

impl Peeked {
    pub fn truncated(&self) -> bool {
        self.text.len() >= PEEK_BYTES
    }

    pub fn source(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        if !out.ends_with(b"\r\n\r\n") && !out.ends_with(b"\n\n") {
            out.extend_from_slice(b"\r\n");
        }
        let text = if self.truncated() {
            match self.text.iter().rposition(|b| *b == b'\n') {
                Some(i) => self.text.get(..=i).unwrap_or_default(),
                None => &self.text,
            }
        } else {
            &self.text
        };
        out.extend_from_slice(text);
        out
    }
}

fn number_after(text: &str, key: &str) -> Option<i64> {
    let at = text.find(key)? + key.len();
    let digits: String = text.get(at..)?.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn quoted(rest: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = rest.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => out.extend(chars.next().map(|(_, c)| c)),
            '"' => return Some((out, i + 1)),
            _ => out.push(c),
        }
    }
    None
}

pub fn parse_peek(line: ImapLine) -> Option<Peeked> {
    let text = line.text;
    if !text.contains("FETCH") {
        return None;
    }
    let mut p = Peeked { uid: number_after(&text, "UID ")?, ..Peeked::default() };
    p.size = number_after(&text, "RFC822.SIZE ").and_then(|n| usize::try_from(n).ok());
    if let Some(at) = text.find("FLAGS (") {
        let rest = text.get(at + 7..).unwrap_or_default();
        p.flags = rest.split(')').next().unwrap_or_default().split(' ').filter(|s| !s.is_empty()).map(String::from).collect();
    }
    let mut literals = line.literals.into_iter();
    let mut pos = 0;
    while let Some(found) = text.get(pos..).and_then(|t| t.find("BODY[")) {
        let start = pos + found + 5;
        let Some(close) = text.get(start..).and_then(|t| t.find(']')) else { break };
        let section = text.get(start..start + close).unwrap_or_default().to_ascii_uppercase();
        let mut at = start + close + 1;
        if text.get(at..).is_some_and(|t| t.starts_with('<')) {
            at += text.get(at..).and_then(|t| t.find('>')).map_or(0, |i| i + 1);
        }
        let rest = text.get(at..).unwrap_or_default().trim_start_matches(' ');
        let value = if rest.starts_with('"') {
            let (v, used) = quoted(rest).unwrap_or_default();
            pos = text.len() - rest.len() + used;
            v.into_bytes()
        } else if rest.get(..3).is_some_and(|w| w.eq_ignore_ascii_case("NIL")) {
            pos = text.len() - rest.len() + 3;
            vec![]
        } else {
            pos = at;
            literals.next().unwrap_or_default()
        };
        if section.starts_with("HEADER") {
            p.header = value;
        } else if section == "TEXT" {
            p.text = value;
        }
    }
    Some(p)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;

    #[test]
    fn peek_lines_map_literals_to_sections() {
        let line = ImapLine {
            text: "* 3 FETCH (UID 12 FLAGS (\\Seen $Junk) RFC822.SIZE 9000 BODY[HEADER.FIELDS (FROM SUBJECT)]  BODY[TEXT]<0> )".into(),
            literals: vec![b"Subject: hi\r\n\r\n".to_vec(), b"body".to_vec()],
            ..Default::default()
        };
        let p = parse_peek(line).unwrap();
        assert_eq!((p.uid, p.size, p.flags.clone()), (12, Some(9000), vec!["\\Seen".to_string(), "$Junk".to_string()]));
        assert_eq!(p.header, b"Subject: hi\r\n\r\n");
        assert_eq!(p.text, b"body");
        assert_eq!(p.source(), b"Subject: hi\r\n\r\nbody");

        let line = ImapLine {
            text: "* 1 FETCH (UID 5 FLAGS () BODY[TEXT]<0> \"\" BODY[HEADER.FIELDS (FROM)] )".into(),
            literals: vec![b"From: a@b.c\r\n\r\n".to_vec()],
            ..Default::default()
        };
        let p = parse_peek(line).unwrap();
        assert!(p.flags.is_empty() && p.text.is_empty());
        assert_eq!(p.header, b"From: a@b.c\r\n\r\n");

        let line = ImapLine { text: "* 1 FETCH (UID 6 BODY[HEADER.FIELDS (FROM)] NIL BODY[TEXT]<0> )".into(), literals: vec![b"x".to_vec()], ..Default::default() };
        let p = parse_peek(line).unwrap();
        assert!(p.header.is_empty());
        assert_eq!(p.text, b"x");
        assert!(parse_peek(ImapLine { text: "* 2 EXISTS".into(), ..Default::default() }).is_none());
    }

    #[test]
    fn truncated_text_is_cut_at_a_line_end() {
        let mut text = b"line one\r\n".repeat(PEEK_BYTES / 10 + 1);
        text.extend_from_slice(b"partial");
        let p = Peeked { header: b"Subject: x\r\n\r\n".to_vec(), text, ..Peeked::default() };
        assert!(p.truncated());
        assert!(p.source().ends_with(b"line one\r\n"));
    }
}
