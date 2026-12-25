use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use tokio::time::Instant;

use crate::lean;
use crate::net::{LineConn, NetError, Security};
use crate::oauth::xoauth2_initial_response;

#[derive(Debug, thiserror::Error)]
pub enum ImapError {
    #[error("{0}")]
    Protocol(String),
    /// The server refused the OAuth access token.
    #[error("OAuth sign-in was rejected: {0}")]
    AuthRejected(String),
    #[error(transparent)]
    Net(#[from] NetError),
}

pub type ImapResult<T> = Result<T, ImapError>;

fn err<T>(msg: impl Into<String>) -> ImapResult<T> {
    Err(ImapError::Protocol(msg.into()))
}

#[derive(Debug, Clone, Default)]
pub struct ImapLine {
    pub text: String,
    pub literals: Vec<Vec<u8>>,
    /// Where in `text` each literal stood (its `{n}` marker is removed from `text`).
    pub literal_at: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct ImapResponse {
    pub untagged: Vec<ImapLine>,
    pub status: String,
    pub text: String,
}

impl ImapResponse {
    pub fn is_ok(&self) -> bool {
        self.status == "OK"
    }
}

#[derive(Debug, Clone)]
pub struct FetchedMessage {
    pub uid: u32,
    pub flags: Vec<String>,
    pub source: Vec<u8>,
    /// `source` was rebuilt from BODYSTRUCTURE without attachment bodies; read it with
    /// [`crate::mime::parse_lean`].
    pub lean: bool,
}

/// A message is fetched lean only when that leaves at least this much on the server;
/// below it, one whole-message FETCH is cheaper than the extra round trip.
pub const LEAN_MIN_SKIP: u64 = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleEnd {
    Activity,
    Refresh,
    Woken,
    Unsupported,
}

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new($pat).ok());
    };
}

re!(EXISTS, r"^\* (\d+) EXISTS");
re!(UIDVALIDITY, r"UIDVALIDITY (\d+)");
re!(UIDNEXT, r"UIDNEXT (\d+)");
re!(UID, r"UID (\d+)");
re!(FLAGS, r"FLAGS \(([^)]*)\)");

fn capture<'a>(re: &LazyLock<Option<Regex>>, text: &'a str) -> Option<&'a str> {
    re.as_ref()?.captures(text)?.get(1).map(|m| m.as_str())
}

pub struct ImapClient {
    conn: LineConn,
    tag: u32,
    pub exists: u32,
    pub uid_validity: String,
    pub uid_next: Option<u32>,
}

impl ImapClient {
    pub async fn connect(host: &str, port: u16, security: Security) -> ImapResult<Self> {
        let conn = LineConn::connect(host, port, security).await?;
        let mut client = Self { conn, tag: 0, exists: 0, uid_validity: String::new(), uid_next: None };
        let greeting = client.conn.read_line().await?;
        if !(greeting.starts_with("* OK") || greeting.starts_with("* PREAUTH")) {
            return err(format!("unexpected greeting: {}", truncate(&greeting)));
        }
        if security == Security::StartTls && !client.conn.is_tls() {
            let r = client.execute("STARTTLS").await?;
            if !r.is_ok() {
                return err(format!("server refused STARTTLS: {}", r.text));
            }
            client.conn.start_tls().await?;
        }
        Ok(client)
    }

    pub async fn login(&mut self, user: &str, password: &str) -> ImapResult<()> {
        let cmd = format!("LOGIN {} {}", quote(user)?, quote(password)?);
        let r = self.execute(&cmd).await?;
        if !r.is_ok() {
            return err(format!("login failed: {}", r.text));
        }
        Ok(())
    }

    pub async fn authenticate_oauth(&mut self, user: &str, access_token: &str) -> ImapResult<()> {
        let tag = self.next_tag();
        let credential = xoauth2_initial_response(user, access_token);
        self.conn.write(format!("{tag} AUTHENTICATE XOAUTH2 {credential}\r\n").as_bytes()).await?;
        let prefix = format!("{tag} ");
        let mut challenges = 0;
        loop {
            let line = self.conn.read_line().await?;
            if line.starts_with('+') {
                challenges += 1;
                if challenges > 4 {
                    return Err(ImapError::AuthRejected("the server kept challenging".into()));
                }
                self.conn.write(b"\r\n").await?;
                continue;
            }
            if let Some(rest) = line.strip_prefix(&prefix) {
                if !rest.starts_with("OK") {
                    return Err(ImapError::AuthRejected(rest.to_string()));
                }
                return Ok(());
            }
        }
    }

    pub async fn select(&mut self, mailbox: &str) -> ImapResult<ImapResponse> {
        let r = self.execute(&format!("SELECT {}", quote(mailbox)?)).await?;
        if !r.is_ok() {
            return err(format!("could not open {mailbox}: {}", r.text));
        }
        self.uid_next = None;
        for line in &r.untagged {
            if let Some(n) = capture(&UIDNEXT, &line.text) {
                self.uid_next = n.parse().ok();
            }
            if let Some(n) = capture(&EXISTS, &line.text) {
                self.exists = n.parse().unwrap_or(0);
            }
            if let Some(v) = capture(&UIDVALIDITY, &line.text) {
                self.uid_validity = v.to_string();
            }
        }
        Ok(r)
    }

    pub async fn fetch(&mut self, range: &str, by_uid: bool) -> ImapResult<Vec<FetchedMessage>> {
        let cmd = format!("{}FETCH {range} (UID FLAGS BODY.PEEK[])", if by_uid { "UID " } else { "" });
        let r = self.execute(&cmd).await?;
        fetch_outcome(r)
    }

    /// Like [`Self::fetch`], but leaves attachment bodies on the server: reads BODYSTRUCTURE
    /// first, then downloads only the header and text parts of messages carrying at least
    /// [`LEAN_MIN_SKIP`] bytes of attachments. Smaller messages, single-part ones and any
    /// the server describes oddly are fetched whole, as is everything if the server
    /// refuses BODYSTRUCTURE.
    pub async fn fetch_lean(&mut self, range: &str, by_uid: bool) -> ImapResult<Vec<FetchedMessage>> {
        let cmd = format!("{}FETCH {range} (UID FLAGS BODYSTRUCTURE)", if by_uid { "UID " } else { "" });
        let r = self.execute(&cmd).await?;
        if !r.is_ok() {
            return self.fetch(range, by_uid).await;
        }
        // uid -> (flags, whether BODYSTRUCTURE came back, the structure if it parsed).
        let mut described: BTreeMap<u32, (Vec<String>, bool, Option<lean::Part>)> = BTreeMap::new();
        for line in r.untagged {
            if !line.text.contains("FETCH") {
                continue;
            }
            let Some(f) = lean::parse_fetch_line(line) else {
                // Can't tell which messages this covered, so don't risk skipping one.
                return self.fetch(range, by_uid).await;
            };
            let Some(uid) = f.uid else { continue };
            // Unsolicited FETCH responses (flag changes elsewhere in the mailbox) can
            // arrive mid-command; only messages we asked for count.
            if !in_set(range, if by_uid { uid } else { f.seq }) {
                continue;
            }
            let entry = described.entry(uid).or_default();
            if let Some(flags) = f.flags {
                entry.0 = flags;
            }
            if let Some(s) = f.items.get("BODYSTRUCTURE") {
                entry.1 = true;
                entry.2 = lean::parse_structure(s);
            }
        }
        let mut whole: Vec<u32> = Vec::new();
        let mut groups: BTreeMap<String, Vec<(u32, Vec<String>, lean::Part)>> = BTreeMap::new();
        for (uid, (flags, _, part)) in described.into_iter().filter(|(_, (_, answered, _))| *answered) {
            match part.and_then(|p| lean::plan(&p).filter(|plan| plan.skipped >= LEAN_MIN_SKIP).map(|plan| (p, plan))) {
                Some((part, plan)) => groups.entry(plan.items.join(" ")).or_default().push((uid, flags, part)),
                None => whole.push(uid),
            }
        }
        let mut out = Vec::new();
        for (items, members) in groups {
            let uids: Vec<u32> = members.iter().map(|m| m.0).collect();
            let r = self.execute(&format!("UID FETCH {} (UID {items})", uid_set(&uids))).await?;
            if !r.is_ok() {
                whole.extend(uids);
                continue;
            }
            let mut got: HashMap<u32, HashMap<String, lean::Value>> = HashMap::new();
            for f in r.untagged.into_iter().filter(|l| l.text.contains("FETCH")).filter_map(lean::parse_fetch_line) {
                if let Some(uid) = f.uid {
                    got.entry(uid).or_default().extend(f.items);
                }
            }
            for (uid, flags, part) in members {
                match got.get_mut(&uid).and_then(|sections| lean::rebuild(&part, sections)) {
                    Some(source) => out.push(FetchedMessage { uid, flags, source, lean: true }),
                    None => whole.push(uid),
                }
            }
        }
        if !whole.is_empty() {
            whole.sort_unstable();
            out.extend(self.fetch(&uid_set(&whole), true).await?);
        }
        out.sort_by_key(|m| m.uid);
        Ok(out)
    }

    /// UID, flags and Message-ID header only, for flag/deletion reconciliation.
    pub async fn fetch_headers(&mut self, range: &str) -> ImapResult<Vec<FetchedMessage>> {
        let r = self.execute(&format!("UID FETCH {range} (UID FLAGS BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])")).await?;
        if !r.is_ok() {
            return err(format!("fetch failed: {}", r.text));
        }
        Ok(parse_fetch(r.untagged))
    }

    /// The address headers of one message, for working out who a reply goes to.
    pub async fn fetch_address_headers(&mut self, uid: u32) -> ImapResult<Option<Vec<u8>>> {
        let r = self.execute(&format!("UID FETCH {uid} (UID BODY.PEEK[HEADER.FIELDS (FROM REPLY-TO TO CC)])")).await?;
        if !r.is_ok() {
            return Ok(None);
        }
        Ok(parse_fetch(r.untagged).into_iter().find(|m| m.uid == uid).map(|m| m.source))
    }

    /// The mailbox the server marks `\Sent` (RFC 6154), if it advertises one.
    pub async fn special_use_sent(&mut self) -> ImapResult<Option<String>> {
        let r = self.execute("LIST \"\" \"*\"").await?;
        if !r.is_ok() {
            return Ok(None);
        }
        Ok(r.untagged.iter().find_map(|l| sent_from_list_line(&l.text)))
    }

    /// APPENDs a complete RFC 822 message (CRLF line endings) to `mailbox`.
    pub async fn append(&mut self, mailbox: &str, flags: &str, message: &[u8]) -> ImapResult<()> {
        let tag = self.next_tag();
        let prefix = format!("{tag} ");
        self.conn.write(format!("{tag} APPEND {} ({flags}) {{{}}}\r\n", quote(mailbox)?, message.len()).as_bytes()).await?;
        loop {
            let line = self.conn.read_line().await?;
            if line.starts_with('+') {
                break;
            }
            if let Some(rest) = line.strip_prefix(&prefix) {
                return err(format!("server refused APPEND: {}", truncate(rest)));
            }
        }
        let mut data = message.to_vec();
        data.extend_from_slice(b"\r\n");
        self.conn.write(&data).await?;
        loop {
            let line = self.conn.read_line().await?;
            if let Some(rest) = line.strip_prefix(&prefix) {
                if rest.starts_with("OK") {
                    return Ok(());
                }
                return err(format!("server refused APPEND: {}", truncate(rest)));
            }
        }
    }

    pub async fn last_uid(&mut self) -> ImapResult<u32> {
        if let Some(next) = self.uid_next {
            return Ok(next.saturating_sub(1));
        }
        if self.exists == 0 {
            return Ok(0);
        }
        let r = self.execute("FETCH * (UID)").await?;
        if !r.is_ok() {
            return err(format!("fetch failed: {}", r.text));
        }
        Ok(r.untagged.iter().filter_map(|l| capture(&UID, &l.text)?.parse::<u32>().ok()).max().unwrap_or(0))
    }

    pub async fn uid_search(&mut self, criteria: &str) -> ImapResult<Vec<u32>> {
        let r = self.execute(&format!("UID SEARCH {criteria}")).await?;
        if !r.is_ok() {
            return err(format!("search failed: {}", r.text));
        }
        Ok(search_results(&r))
    }

    pub async fn add_seen_flag(&mut self, uid: u32) -> ImapResult<()> {
        self.execute(&format!("UID STORE {uid} +FLAGS (\\Seen)")).await?;
        Ok(())
    }

    pub async fn add_seen_flags(&mut self, uids: &[u32]) -> ImapResult<()> {
        let mut sorted = uids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        for chunk in sorted.chunks(500) {
            self.execute(&format!("UID STORE {} +FLAGS.SILENT (\\Seen)", uid_set(chunk))).await?;
        }
        Ok(())
    }

    pub async fn search_message_id(&mut self, message_id: &str) -> ImapResult<Vec<u32>> {
        let r = self.execute(&format!("UID SEARCH HEADER MESSAGE-ID {}", quote(message_id)?)).await?;
        if !r.is_ok() {
            return Ok(vec![]);
        }
        Ok(search_results(&r))
    }

    /// IDLE until the mailbox reports EXISTS/RECENT, the refresh deadline passes,
    /// or `wake` fires. Unlike the Swift client, activity ends IDLE immediately,
    /// and a refused IDLE is reported as `Unsupported` so the caller can poll.
    pub async fn idle(&mut self, refresh: Duration, wake: &tokio::sync::Notify) -> ImapResult<(IdleEnd, Vec<ImapLine>)> {
        let tag = self.next_tag();
        self.conn.write(format!("{tag} IDLE\r\n").as_bytes()).await?;
        let prefix = format!("{tag} ");
        let mut lines = Vec::new();
        loop {
            let line = self.read_logical_line().await?;
            if line.text.starts_with('+') {
                break;
            }
            if line.text.starts_with(&prefix) {
                return Ok((IdleEnd::Unsupported, lines));
            }
            lines.push(line);
        }

        enum Step {
            Data,
            Deadline,
            Woken,
        }
        let deadline = Instant::now() + refresh;
        let mut reason: Option<IdleEnd> = None;
        let mut done_at: Option<Instant> = None;
        let mut pending_activity = lines.iter().any(is_activity);
        loop {
            if pending_activity && reason.is_none() {
                reason = Some(IdleEnd::Activity);
            }
            if reason.is_some() && done_at.is_none() {
                self.conn.write(b"DONE\r\n").await?;
                done_at = Some(Instant::now());
            }
            if self.conn.has_line() {
                let line = self.read_logical_line().await?;
                if line.text.starts_with(&prefix) {
                    return Ok((reason.unwrap_or(IdleEnd::Refresh), lines));
                }
                pending_activity |= is_activity(&line);
                lines.push(line);
                continue;
            }
            let step = if let Some(at) = done_at {
                tokio::select! {
                    r = self.conn.fill() => { r?; Step::Data }
                    _ = tokio::time::sleep_until(at + Duration::from_secs(60)) => {
                        return err("server did not finish IDLE");
                    }
                }
            } else {
                tokio::select! {
                    r = self.conn.fill() => { r?; Step::Data }
                    _ = tokio::time::sleep_until(deadline) => Step::Deadline,
                    _ = wake.notified() => Step::Woken,
                }
            };
            match step {
                Step::Data => {}
                Step::Deadline => reason = Some(IdleEnd::Refresh),
                Step::Woken => reason = Some(IdleEnd::Woken),
            }
        }
    }

    pub async fn logout(&mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(5), self.execute("LOGOUT")).await;
        self.conn.close().await;
    }

    pub async fn close(&mut self) {
        self.conn.close().await;
    }

    fn next_tag(&mut self) -> String {
        self.tag = self.tag.wrapping_add(1);
        format!("A{:04}", self.tag)
    }

    pub async fn execute(&mut self, command: &str) -> ImapResult<ImapResponse> {
        if command.contains(['\r', '\n']) {
            return err("refusing to send a command containing a line break");
        }
        let tag = self.next_tag();
        self.conn.write(format!("{tag} {command}\r\n").as_bytes()).await?;
        let prefix = format!("{tag} ");
        let mut untagged = Vec::new();
        loop {
            let line = self.read_logical_line().await?;
            if let Some(rest) = line.text.strip_prefix(&prefix) {
                let (status, text) = match rest.split_once(' ') {
                    Some((s, t)) => (s.to_string(), t.to_string()),
                    None if rest.is_empty() => ("BAD".to_string(), String::new()),
                    None => (rest.to_string(), String::new()),
                };
                return Ok(ImapResponse { untagged, status, text });
            }
            if line.text.starts_with("* BYE") {
                return err(format!("server closed the session: {}", truncate(&line.text)));
            }
            untagged.push(line);
        }
    }

    async fn read_logical_line(&mut self) -> ImapResult<ImapLine> {
        let mut text = self.conn.read_line().await?;
        let mut literals = Vec::new();
        let mut literal_at = Vec::new();
        let mut total = 0usize;
        while let Some(size) = trailing_literal_size(&text)? {
            total = total.saturating_add(size);
            if total > crate::net::MAX_LITERAL || literals.len() > 10_000 {
                return err("server response is too large");
            }
            literals.push(self.conn.read_exact(size).await?);
            if let Some(brace) = text.rfind('{') {
                text.truncate(brace);
            }
            literal_at.push(text.len());
            let next = self.conn.read_line().await?;
            if text.len().saturating_add(next.len()) > crate::net::MAX_LINE {
                return err("server sent an overlong response line");
            }
            text.push_str(&next);
        }
        Ok(ImapLine { text, literals, literal_at })
    }
}

/// `* LIST (\\HasNoChildren \\Sent) "/" "Sent Items"` becomes `Some("Sent Items")`.
pub fn sent_from_list_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("* LIST ")?;
    let (attrs, rest) = rest.strip_prefix('(')?.split_once(')')?;
    if !attrs.split(' ').any(|a| a.eq_ignore_ascii_case("\\Sent")) {
        return None;
    }
    let rest = rest.trim_start();
    // Skip the hierarchy delimiter: a quoted char or NIL.
    let rest = if let Some(r) = rest.strip_prefix("NIL") {
        r
    } else {
        let inner = rest.strip_prefix('"')?;
        let mut chars = inner.char_indices();
        let mut end = None;
        while let Some((i, c)) = chars.next() {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        inner.get(end? + 1..)?
    };
    let name = rest.trim();
    let name = match name.strip_prefix('"') {
        Some(q) => q.strip_suffix('"')?.replace("\\\"", "\"").replace("\\\\", "\\"),
        None => name.to_string(),
    };
    if name.is_empty() { None } else { Some(name) }
}

fn is_activity(line: &ImapLine) -> bool {
    line.text.contains("EXISTS") || line.text.contains("RECENT")
}

fn search_results(r: &ImapResponse) -> Vec<u32> {
    r.untagged
        .iter()
        .find_map(|l| l.text.strip_prefix("* SEARCH"))
        .map(|rest| rest.split(' ').filter_map(|s| s.parse().ok()).collect())
        .unwrap_or_default()
}

/// The messages of a body FETCH reply. A tagged NO means the server could not return
/// some messages (for example, one was expunged or is damaged); the untagged replies
/// that did arrive are kept, so the caller can store them and retry or skip the rest.
/// Any other status is an error.
pub fn fetch_outcome(r: ImapResponse) -> ImapResult<Vec<FetchedMessage>> {
    match r.status.as_str() {
        "OK" => Ok(parse_fetch(r.untagged)),
        "NO" => {
            let got = parse_fetch(r.untagged);
            tracing::warn!(kept = got.len(), reason = %truncate(&r.text), "imap: FETCH ended with NO; keeping the partial result");
            Ok(got)
        }
        _ => err(format!("fetch failed: {}", r.text)),
    }
}

pub fn parse_fetch(untagged: Vec<ImapLine>) -> Vec<FetchedMessage> {
    let mut out = Vec::new();
    for mut line in untagged {
        if !line.text.contains("FETCH") {
            continue;
        }
        let Some(uid) = capture(&UID, &line.text).and_then(|u| u.parse::<u32>().ok()) else { continue };
        let Some(source) = line.literals.pop() else { continue };
        let flags = capture(&FLAGS, &line.text)
            .map(|f| f.split(' ').filter(|s| !s.is_empty()).map(String::from).collect())
            .unwrap_or_default();
        out.push(FetchedMessage { uid, flags, source, lean: false });
    }
    out
}

/// `{123}` or `{123+}` at the end of a line. A brace group that is not a valid
/// size is an error rather than being read as text.
pub fn trailing_literal_size(line: &str) -> ImapResult<Option<usize>> {
    let Some(inner) = line.strip_suffix('}') else { return Ok(None) };
    let Some(brace) = inner.rfind('{') else { return Ok(None) };
    let digits = inner.get(brace + 1..).unwrap_or_default();
    let digits = digits.strip_suffix('+').unwrap_or(digits);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    match digits.parse::<usize>() {
        Ok(n) => Ok(Some(n)),
        Err(_) => err(format!("server announced an impossible literal size {{{digits}}}")),
    }
}

pub fn quote(value: &str) -> ImapResult<String> {
    if value.contains(['\r', '\n', '\0']) {
        return err("value contains a line break, which IMAP cannot carry");
    }
    Ok(format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")))
}

fn truncate(s: &str) -> String {
    s.chars().take(200).collect()
}

/// Whether `n` is in an IMAP sequence set such as `1:3,7,9:*`.
pub fn in_set(spec: &str, n: u32) -> bool {
    let val = |s: &str| if s == "*" { Some(u32::MAX) } else { s.parse::<u32>().ok() };
    spec.split(',').any(|part| match part.split_once(':') {
        Some((a, b)) => match (val(a), val(b)) {
            (Some(a), Some(b)) => (a.min(b)..=a.max(b)).contains(&n),
            _ => false,
        },
        None => val(part).is_some_and(|v| v == n || v == u32::MAX),
    })
}

/// `1,2,3,7,8` → `1:3,7:8`.
pub fn uid_set(uids: &[u32]) -> String {
    let mut out = String::new();
    let mut iter = uids.iter().copied().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&end.wrapping_add(1)) {
            end = end.wrapping_add(1);
            iter.next();
        }
        if !out.is_empty() {
            out.push(',');
        }
        if start == end {
            out.push_str(&start.to_string());
        } else {
            out.push_str(&format!("{start}:{end}"));
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn fetch_no_keeps_partial_results() {
        let line = |uid: u32| ImapLine {
            text: format!("* {uid} FETCH (UID {uid} FLAGS () BODY[] )"),
            literals: vec![b"x".to_vec()],
            literal_at: vec![],
        };
        let no = ImapResponse { untagged: vec![line(5), line(7)], status: "NO".into(), text: "Some messages could not be FETCHed".into() };
        let got: Vec<u32> = fetch_outcome(no).unwrap().into_iter().map(|m| m.uid).collect();
        assert_eq!(got, vec![5, 7]);
        let empty_no = ImapResponse { untagged: vec![], status: "NO".into(), text: "gone".into() };
        assert!(fetch_outcome(empty_no).unwrap().is_empty());
        let bad = ImapResponse { untagged: vec![line(5)], status: "BAD".into(), text: "syntax".into() };
        assert!(fetch_outcome(bad).is_err());
    }

    #[test]
    fn literal_sizes() {
        assert_eq!(trailing_literal_size("* 1 FETCH (BODY[] {12}").unwrap(), Some(12));
        assert_eq!(trailing_literal_size("* 1 FETCH (BODY[] {12+}").unwrap(), Some(12));
        assert_eq!(trailing_literal_size("* OK {abc}").unwrap(), None);
        assert_eq!(trailing_literal_size("* OK {-1}").unwrap(), None);
        assert_eq!(trailing_literal_size("* OK {}").unwrap(), None);
        assert!(trailing_literal_size("* OK {99999999999999999999999999}").is_err());
        assert_eq!(trailing_literal_size("plain").unwrap(), None);
    }

    #[test]
    fn sent_mailbox_from_special_use() {
        assert_eq!(sent_from_list_line("* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent Items\"").as_deref(), Some("Sent Items"));
        assert_eq!(sent_from_list_line("* LIST (\\Sent) \".\" Sent").as_deref(), Some("Sent"));
        assert_eq!(sent_from_list_line("* LIST (\\Sent) NIL \"Gesendet\"").as_deref(), Some("Gesendet"));
        assert_eq!(sent_from_list_line("* LIST (\\HasNoChildren) \"/\" \"INBOX\""), None);
        assert_eq!(sent_from_list_line("* LIST (\\Drafts) \"/\" \"Sent\""), None);
    }

    #[test]
    fn quoting() {
        assert_eq!(quote(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
        assert!(quote("a\r\nb").is_err());
    }

    #[test]
    fn sequence_set_membership() {
        assert!(in_set("1:3,7,9:*", 2) && in_set("1:3,7,9:*", 7) && in_set("1:3,7,9:*", 4000));
        assert!(!in_set("1:3,7,9:*", 5) && !in_set("1:3,7,9:*", 8));
        assert!(in_set("5:2", 3) && in_set("*", 12) && !in_set("x", 1));
    }

    #[test]
    fn uid_sets() {
        assert_eq!(uid_set(&[1, 2, 3, 7, 9, 10]), "1:3,7,9:10");
        assert_eq!(uid_set(&[]), "");
        assert_eq!(uid_set(&[u32::MAX]), "4294967295");
    }

    #[test]
    fn fetch_parsing_skips_malformed() {
        let lines = vec![
            ImapLine { text: "* 1 FETCH (UID 5 FLAGS (\\Seen \\Answered) BODY[] )".into(), literals: vec![b"x".to_vec()], literal_at: vec![] },
            ImapLine { text: "* 2 FETCH (FLAGS ())".into(), literals: vec![b"y".to_vec()], literal_at: vec![] },
            ImapLine { text: "* 3 FETCH (UID 99999999999 BODY[] )".into(), literals: vec![b"z".to_vec()], literal_at: vec![] },
            ImapLine { text: "* 4 FETCH (UID 6)".into(), literals: vec![], literal_at: vec![] },
        ];
        let out = parse_fetch(lines);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].uid, 5);
        assert_eq!(out[0].flags, vec!["\\Seen", "\\Answered"]);
    }
}
