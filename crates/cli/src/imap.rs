use std::sync::LazyLock;

use regex::Regex;

use crate::error::{CliError, Res};
use crate::net::LineConnection;

pub struct ImapLine {
    pub text: String,
    pub literals: Vec<Vec<u8>>,
}

pub struct ImapResponse {
    pub untagged: Vec<ImapLine>,
    pub status: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct FetchedMessage {
    pub uid: i64,
    pub flags: Vec<String>,
    pub source: Vec<u8>,
}

pub struct ImapClient {
    conn: LineConnection,
    tag: u32,
    pub exists: i64,
}

fn re(p: &str) -> Option<Regex> {
    Regex::new(p).ok()
}

static EXISTS: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"^\* (\d+) EXISTS"));
static UID: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"UID (\d+)"));
static FLAGS: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"FLAGS \(([^)]*)\)"));

fn capture(r: &LazyLock<Option<Regex>>, text: &str) -> Option<String> {
    r.as_ref()?.captures(text)?.get(1).map(|m| m.as_str().to_string())
}

pub fn quote(v: &str) -> String {
    format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn trailing_literal_size(line: &str) -> Option<usize> {
    let inner = line.strip_suffix('}')?;
    let brace = inner.rfind('{')?;
    let digits = inner.get(brace + 1..)?;
    let digits = digits.strip_suffix('+').unwrap_or(digits);
    digits.parse().ok()
}

fn sanitize(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

impl ImapClient {
    pub fn connect(host: &str, port: u16, tls: bool) -> Res<Self> {
        let mut conn = LineConnection::open(host, port, tls)?;
        let greeting = conn.read_line()?;
        if !(greeting.starts_with("* OK") || greeting.starts_with("* PREAUTH")) {
            return Err(CliError(format!("unexpected greeting: {greeting}")));
        }
        Ok(Self { conn, tag: 0, exists: 0 })
    }

    fn next_tag(&mut self) -> String {
        self.tag += 1;
        format!("A{:04}", self.tag)
    }

    pub fn login(&mut self, user: &str, password: &str) -> Res<()> {
        let r = self.execute(&format!("LOGIN {} {}", quote(&sanitize(user)), quote(&sanitize(password))))?;
        if r.status != "OK" {
            return Err(CliError(format!("login failed: {}", r.text)));
        }
        Ok(())
    }

    pub fn authenticate_oauth(&mut self, user: &str, token: &str) -> Res<()> {
        use base64::Engine;
        let tag = self.next_tag();
        let payload = format!("user={}\u{1}auth=Bearer {}\u{1}\u{1}", sanitize(user), sanitize(token));
        let credential = base64::engine::general_purpose::STANDARD.encode(payload);
        self.conn.write(&format!("{tag} AUTHENTICATE XOAUTH2 {credential}\r\n"))?;
        let prefix = format!("{tag} ");
        for _ in 0..64 {
            let line = self.conn.read_line()?;
            if line.starts_with('+') {
                self.conn.write("\r\n")?;
                continue;
            }
            if let Some(rest) = line.strip_prefix(&prefix) {
                if !rest.starts_with("OK") {
                    return Err(CliError(format!("OAuth sign-in was rejected: {rest}")));
                }
                return Ok(());
            }
        }
        Err(CliError::new("OAuth sign-in was rejected: no answer"))
    }

    pub fn select(&mut self, mailbox: &str) -> Res<()> {
        let r = self.execute(&format!("SELECT {}", quote(&sanitize(mailbox))))?;
        if r.status != "OK" {
            return Err(CliError(format!("could not open {mailbox}: {}", r.text)));
        }
        for line in &r.untagged {
            if let Some(n) = capture(&EXISTS, &line.text) {
                self.exists = n.parse().unwrap_or(0);
            }
        }
        Ok(())
    }

    pub fn fetch(&mut self, range: &str, by_uid: bool) -> Res<Vec<FetchedMessage>> {
        let r = self.execute(&format!("{}FETCH {range} (UID FLAGS BODY.PEEK[])", if by_uid { "UID " } else { "" }))?;
        if r.status != "OK" {
            return Err(CliError(format!("fetch failed: {}", r.text)));
        }
        let mut out = vec![];
        for line in r.untagged {
            if !line.text.contains("FETCH") {
                continue;
            }
            let Some(uid) = capture(&UID, &line.text).and_then(|u| u.parse::<i64>().ok()) else { continue };
            let Some(source) = line.literals.last().cloned() else { continue };
            let flags = capture(&FLAGS, &line.text).unwrap_or_default().split(' ').filter(|s| !s.is_empty()).map(str::to_string).collect();
            out.push(FetchedMessage { uid, flags, source });
        }
        Ok(out)
    }

    pub fn search_message_id(&mut self, mid: &str) -> Res<Vec<i64>> {
        let r = self.execute(&format!("UID SEARCH HEADER MESSAGE-ID {}", quote(&sanitize(mid))))?;
        if r.status != "OK" {
            return Ok(vec![]);
        }
        for line in &r.untagged {
            if let Some(rest) = line.text.strip_prefix("* SEARCH") {
                return Ok(rest.split(' ').filter_map(|s| s.parse().ok()).collect());
            }
        }
        Ok(vec![])
    }

    pub fn logout(mut self) {
        let _ = self.execute("LOGOUT");
    }

    pub fn execute(&mut self, command: &str) -> Res<ImapResponse> {
        let tag = self.next_tag();
        self.conn.write(&format!("{tag} {command}\r\n"))?;
        let prefix = format!("{tag} ");
        let mut untagged = vec![];
        loop {
            let line = self.read_logical_line()?;
            if let Some(rest) = line.text.strip_prefix(&prefix) {
                let (status, text) = match rest.split_once(' ') {
                    Some((s, t)) => (s.to_string(), t.to_string()),
                    None if rest.is_empty() => ("BAD".to_string(), String::new()),
                    None => (rest.to_string(), String::new()),
                };
                return Ok(ImapResponse { untagged, status, text });
            }
            untagged.push(line);
            if untagged.len() > 1_000_000 {
                return Err(CliError::new("server sent too many lines"));
            }
        }
    }

    fn read_logical_line(&mut self) -> Res<ImapLine> {
        let mut text = self.conn.read_line()?;
        let mut literals = vec![];
        while let Some(size) = trailing_literal_size(&text) {
            literals.push(self.conn.read_count(size)?);
            if let Some(brace) = text.rfind('{') {
                text.truncate(brace);
            }
            text.push_str(&self.conn.read_line()?);
            if literals.len() > 10_000 {
                return Err(CliError::new("server sent too many literals"));
            }
        }
        Ok(ImapLine { text, literals })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_sizes() {
        assert_eq!(trailing_literal_size("* 1 FETCH (BODY[] {12}"), Some(12));
        assert_eq!(trailing_literal_size("{5+}"), Some(5));
        assert_eq!(trailing_literal_size("{-5}"), None);
        assert_eq!(trailing_literal_size("}"), None);
        assert_eq!(quote("a\"b\\"), "\"a\\\"b\\\\\"");
    }
}
