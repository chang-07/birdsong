use std::collections::HashMap;
use std::sync::LazyLock;

use base64::Engine as _;
use birdsong_core::Attachment;
use mail_parser::{MessageParser, MimeHeaders, PartType};
use regex::{Regex, RegexBuilder};

#[derive(Debug, Clone, Default)]
pub struct ParsedEmail {
    pub headers: HashMap<String, Vec<String>>,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    pub date_millis: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EmailAddress {
    pub name: Option<String>,
    pub address: String,
}

impl EmailAddress {
    pub fn display_name(&self) -> &str {
        match &self.name {
            Some(n) if !n.is_empty() => n,
            _ => &self.address,
        }
    }
}

impl ParsedEmail {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_lowercase()).and_then(|v| v.last()).map(String::as_str)
    }

    fn joined(&self, name: &str) -> String {
        self.headers.get(name).map(|v| v.join(" ")).unwrap_or_default()
    }

    pub fn message_id(&self) -> Option<String> {
        self.header("message-id").and_then(first_angle_address)
    }

    pub fn references(&self) -> Vec<String> {
        angle_addresses(&self.joined("references"))
    }

    pub fn in_reply_to(&self) -> Vec<String> {
        angle_addresses(&self.joined("in-reply-to"))
    }

    pub fn subject(&self) -> Option<String> {
        self.header("subject").map(decode_encoded_words)
    }

    pub fn addresses(&self, header: &str) -> Vec<EmailAddress> {
        self.headers
            .get(&header.to_lowercase())
            .map(|vals| vals.iter().flat_map(|v| parse_address_list(v)).collect())
            .unwrap_or_default()
    }

    pub fn from(&self) -> Option<EmailAddress> {
        self.addresses("from").into_iter().next()
    }
}

pub fn parse(data: &[u8]) -> ParsedEmail {
    parse_with(data, false)
}

/// Header that carries an attachment's size in a message rebuilt from BODYSTRUCTURE,
/// where the attachment's own body was left on the server.
pub const LEAN_SIZE_HEADER: &str = "X-Birdsong-Size";

/// Parses a message rebuilt by the IMAP client from only its text parts. Attachments
/// there have empty bodies, so their sizes come from [`LEAN_SIZE_HEADER`].
pub fn parse_lean(data: &[u8]) -> ParsedEmail {
    parse_with(data, true)
}

fn parse_with(data: &[u8], lean: bool) -> ParsedEmail {
    let (header_bytes, _) = split_headers_and_body(data);
    let mut email = ParsedEmail { headers: parse_headers(header_bytes), ..Default::default() };

    let parsed = MessageParser::default().parse(data);
    if let Some(msg) = &parsed {
        let mut walk = Walk { msg, attachments: Vec::new(), html: Vec::new(), depth: 0, lean };
        email.text = walk.extract(0);
        email.attachments = walk.attachments;
        email.html = (!walk.html.is_empty()).then(|| walk.html.concat());
    }
    email.date_millis = email
        .header("date")
        .and_then(parse_date)
        .or_else(|| parsed.as_ref().and_then(|m| m.date()).map(|d| d.to_timestamp().saturating_mul(1000)));
    email
}

pub fn thread_key(email: &ParsedEmail) -> String {
    if let Some(root) = email.references().into_iter().next() {
        return root;
    }
    if let Some(parent) = email.in_reply_to().into_iter().next() {
        return parent;
    }
    if let Some(own) = email.message_id() {
        return own;
    }
    format!("subject:{}", normalize_subject(&email.subject().unwrap_or_default()))
}

struct Walk<'a, 'b> {
    msg: &'a mail_parser::Message<'b>,
    attachments: Vec<Attachment>,
    /// HTML body parts in document order. Parts of a multipart/mixed (text split around
    /// an inline image) are all kept; of alternatives, only the chosen one.
    html: Vec<String>,
    depth: usize,
    lean: bool,
}

fn lean_size(part: &mail_parser::MessagePart) -> Option<i64> {
    // The rebuild strips any the sender wrote and appends its own; take the last regardless.
    let h = part.headers.iter().rev().find(|h| h.name.as_str().eq_ignore_ascii_case(LEAN_SIZE_HEADER))?;
    h.value.as_text()?.trim().parse().ok()
}

const MAX_DEPTH: usize = 32;

impl Walk<'_, '_> {
    fn extract(&mut self, id: usize) -> String {
        let Some(part) = self.msg.parts.get(id) else { return String::new() };
        let mime = mime_type(part);
        match &part.body {
            PartType::Multipart(children) => {
                if self.depth >= MAX_DEPTH {
                    return String::new();
                }
                self.depth += 1;
                let alternative = mime.starts_with("multipart/alternative");
                // The html parts the latest html-bearing alternative added, as a range of `self.html`.
                let mut chosen_html: Option<(usize, usize)> = None;
                let mut alternatives: Vec<(String, String)> = Vec::new();
                for child_id in children {
                    let child_id = *child_id as usize;
                    let Some(child) = self.msg.parts.get(child_id) else { continue };
                    let disposition_attachment = child
                        .content_disposition()
                        .is_some_and(|d| d.ctype().to_ascii_lowercase().starts_with("attachment"));
                    let filename = child.attachment_name();
                    if disposition_attachment || filename.is_some() {
                        let name = filename.map(decode_encoded_words).unwrap_or_else(|| "attachment".into());
                        self.attachments.push(Attachment {
                            filename: name,
                            mime_type: mime_type(child),
                            size: self
                                .lean
                                .then(|| lean_size(child))
                                .flatten()
                                .unwrap_or_else(|| i64::try_from(child.contents().len()).unwrap_or(i64::MAX)),
                            ..Default::default()
                        });
                        continue;
                    }
                    let html_before = self.html.len();
                    let text = self.extract(child_id);
                    if alternative && self.html.len() > html_before {
                        // Alternatives are the same content: keep only the last (best) html.
                        if let Some((start, end)) = chosen_html.take() {
                            self.html.drain(start..end);
                            let removed = end - start;
                            chosen_html = Some((html_before - removed, self.html.len()));
                        } else {
                            chosen_html = Some((html_before, self.html.len()));
                        }
                    }
                    if !text.is_empty() {
                        alternatives.push((mime_type(child), text));
                    }
                }
                self.depth -= 1;
                if alternative {
                    if let Some((_, plain)) = alternatives.iter().find(|(t, _)| t.starts_with("text/plain")) {
                        return clean_plain(plain);
                    }
                    return alternatives.into_iter().next().map(|(_, t)| t).unwrap_or_default();
                }
                join_parts(alternatives)
            }
            PartType::Html(html) => {
                self.html.push(html.to_string());
                html_to_text(html)
            }
            PartType::Text(text) => {
                if mime.starts_with("text/html") {
                    self.html.push(text.to_string());
                    return html_to_text(text);
                }
                if mime.starts_with("text/calendar") {
                    return ics_summary(text);
                }
                text.trim().to_string()
            }
            PartType::Message(inner) => {
                if self.depth >= MAX_DEPTH {
                    return String::new();
                }
                let mut walk = Walk { msg: inner, attachments: Vec::new(), html: Vec::new(), depth: self.depth + 1, lean: self.lean };
                let body = walk.extract(0);
                let (header_bytes, _) = split_headers_and_body(inner.raw_message());
                let headers = ParsedEmail { headers: parse_headers(header_bytes), ..Default::default() };
                embedded_message_text(&headers, &body)
            }
            PartType::Binary(_) | PartType::InlineBinary(_) => String::new(),
        }
    }
}

/// The body parts of a multipart/mixed (or related) in order, joined. When plain text is
/// there, html siblings are dropped, as before: they usually repeat it.
fn join_parts(parts: Vec<(String, String)>) -> String {
    let has_plain = parts.iter().any(|(t, _)| t.starts_with("text/plain"));
    let pieces: Vec<String> = parts
        .into_iter()
        .filter(|(t, _)| !(has_plain && t.starts_with("text/html")))
        .map(|(t, text)| if t.starts_with("text/plain") { clean_plain(&text) } else { text })
        .filter(|t| !t.is_empty())
        .collect();
    pieces.join("\n\n")
}

/// An inline message/rfc822 part as a short header block and its readable body,
/// instead of its raw source.
fn embedded_message_text(headers: &ParsedEmail, body: &str) -> String {
    let mut out = String::from("---------- Forwarded message ----------");
    if let Some(from) = headers.from() {
        let who = match &from.name {
            Some(n) if !n.is_empty() => format!("{n} <{}>", from.address),
            _ => from.address.clone(),
        };
        out.push_str(&format!("\nFrom: {who}"));
    }
    if let Some(date) = headers.header("date") {
        out.push_str(&format!("\nDate: {date}"));
    }
    if let Some(subject) = headers.subject() {
        out.push_str(&format!("\nSubject: {subject}"));
    }
    if !body.is_empty() {
        out.push_str("\n\n");
        out.push_str(body);
    }
    out
}

/// A text/calendar part as a short summary (what, when, where) instead of raw iCalendar.
/// Text that is not iCalendar is returned trimmed.
pub fn ics_summary(ics: &str) -> String {
    if !ics.contains("BEGIN:VCALENDAR") {
        return ics.trim().to_string();
    }
    // Unfold (RFC 5545 3.1): a line starting with a space or tab continues the last.
    let mut lines: Vec<String> = Vec::new();
    for raw in ics.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        match (line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(line.to_string()),
        }
    }
    let unescape = |v: &str| v.replace("\\n", "\n").replace("\\N", "\n").replace("\\,", ",").replace("\\;", ";").replace("\\\\", "\\");
    let (mut summary, mut start, mut location) = (None, None, None);
    let mut in_event = false;
    for line in &lines {
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_event = true;
            continue;
        }
        if line.eq_ignore_ascii_case("END:VEVENT") {
            break;
        }
        if !in_event {
            continue;
        }
        let Some((name_params, value)) = line.split_once(':') else { continue };
        let mut params = name_params.split(';');
        let name = params.next().unwrap_or_default().to_ascii_uppercase();
        match name.as_str() {
            "SUMMARY" if summary.is_none() => summary = Some(unescape(value)),
            "LOCATION" if location.is_none() => location = Some(unescape(value)),
            "DTSTART" if start.is_none() => {
                let tzid = params.find_map(|p| p.strip_prefix("TZID=")).map(|t| t.trim_matches('"').to_string());
                start = Some(ics_time(value.trim(), tzid.as_deref()));
            }
            _ => {}
        }
    }
    let mut out = String::from("Calendar invitation");
    for (label, value) in [("What", summary), ("When", start), ("Where", location)] {
        if let Some(v) = value.filter(|v| !v.trim().is_empty()) {
            out.push_str(&format!("\n{label}: {}", v.trim()));
        }
    }
    out
}

/// `20261103T100000Z` as `2026-11-03 10:00 UTC`, `20261103` as `2026-11-03`; anything
/// else unchanged. A TZID is named after the time.
fn ics_time(value: &str, tzid: Option<&str>) -> String {
    let digits = |r: std::ops::Range<usize>| value.get(r).filter(|s| s.bytes().all(|b| b.is_ascii_digit()));
    let date = match (digits(0..4), digits(4..6), digits(6..8)) {
        (Some(y), Some(m), Some(d)) => format!("{y}-{m}-{d}"),
        _ => return value.to_string(),
    };
    if value.len() == 8 {
        return date;
    }
    let (Some("T"), Some(h), Some(min)) = (value.get(8..9), digits(9..11), digits(11..13)) else { return value.to_string() };
    let zone = if value.ends_with('Z') {
        " UTC".to_string()
    } else {
        tzid.map(|t| format!(" ({t})")).unwrap_or_default()
    };
    format!("{date} {h}:{min}{zone}")
}

fn mime_type(part: &mail_parser::MessagePart) -> String {
    match part.content_type() {
        Some(ct) => match ct.subtype() {
            Some(sub) => format!("{}/{}", ct.ctype(), sub).to_lowercase(),
            None => ct.ctype().to_lowercase(),
        },
        None => "text/plain".into(),
    }
}

pub fn split_headers_and_body(data: &[u8]) -> (&[u8], &[u8]) {
    if let Some(i) = find(data, b"\r\n\r\n") {
        return (data.get(..i).unwrap_or_default(), data.get(i + 4..).unwrap_or_default());
    }
    if let Some(i) = find(data, b"\n\n") {
        return (data.get(..i).unwrap_or_default(), data.get(i + 2..).unwrap_or_default());
    }
    (data, &[])
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn is_swift_space(c: char) -> bool {
    matches!(
        c,
        '\t' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

fn trim_spaces(s: &str) -> &str {
    s.trim_matches(is_swift_space)
}

const ID_HEADERS: [&str; 3] = ["message-id", "references", "in-reply-to"];

fn decode_header_line(line: &[u8], name: Option<&str>) -> String {
    match std::str::from_utf8(line) {
        Ok(s) => s.to_string(),
        Err(_) if name.is_some_and(|n| ID_HEADERS.contains(&n.to_lowercase().as_str())) => {
            String::from_utf8_lossy(line).into_owned()
        }
        Err(_) => encoding_rs::WINDOWS_1252.decode_without_bom_handling(line).0.into_owned(),
    }
}

pub fn parse_headers(data: &[u8]) -> HashMap<String, Vec<String>> {
    let mut headers: HashMap<String, Vec<String>> = HashMap::new();
    let mut name: Option<String> = None;
    let mut value = String::new();

    let flush = |name: &mut Option<String>, value: &mut String, headers: &mut HashMap<String, Vec<String>>| {
        if let Some(n) = name.take() {
            headers.entry(n.to_lowercase()).or_default().push(trim_spaces(value).to_string());
            value.clear();
        }
    };

    for raw in data.split(|b| *b == b'\n') {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line.is_empty() {
            continue;
        }
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            value.push(' ');
            value.push_str(trim_spaces(&decode_header_line(line, name.as_deref())));
            continue;
        }
        flush(&mut name, &mut value, &mut headers);
        let Some(colon) = line.iter().position(|b| *b == b':') else { continue };
        let n = trim_spaces(&String::from_utf8_lossy(line.get(..colon).unwrap_or_default())).to_string();
        value = trim_spaces(&decode_header_line(line.get(colon + 1..).unwrap_or_default(), Some(&n))).to_string();
        name = Some(n);
    }
    flush(&mut name, &mut value, &mut headers);
    headers
}

pub fn first_angle_address(value: &str) -> Option<String> {
    angle_addresses(value).into_iter().next().or_else(|| {
        let t = trim_spaces(value);
        (!t.is_empty()).then(|| t.to_string())
    })
}

pub fn angle_addresses(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for c in value.chars() {
        match c {
            '<' => current = Some(String::new()),
            '>' => {
                if let Some(token) = current.take()
                    && !token.is_empty()
                {
                    out.push(format!("<{token}>"));
                }
            }
            _ => {
                if let Some(cur) = current.as_mut() {
                    cur.push(c);
                }
            }
        }
    }
    out
}

pub fn parse_address_list(value: &str) -> Vec<EmailAddress> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut in_angles = false;
    let flush = |current: &mut String, out: &mut Vec<EmailAddress>| {
        let t = trim_spaces(current).to_string();
        current.clear();
        if !t.is_empty()
            && let Some(a) = parse_single_address(&t)
        {
            out.push(a);
        }
    };
    for c in value.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                current.push(c);
            }
            '<' if !in_quotes => {
                in_angles = true;
                current.push(c);
            }
            '>' if !in_quotes => {
                in_angles = false;
                current.push(c);
            }
            ',' if !in_quotes && !in_angles => flush(&mut current, &mut out),
            _ => current.push(c),
        }
    }
    flush(&mut current, &mut out);
    out
}

fn parse_single_address(value: &str) -> Option<EmailAddress> {
    if let (Some(open), Some(close)) = (value.rfind('<'), value.rfind('>'))
        && open < close
    {
        let address = trim_spaces(value.get(open + 1..close)?).to_string();
        let mut name = trim_spaces(value.get(..open)?);
        if name.len() >= 2 && name.starts_with('"') && name.ends_with('"') {
            name = name.get(1..name.len() - 1)?;
        }
        if address.is_empty() {
            return None;
        }
        return Some(EmailAddress {
            name: if name.is_empty() { None } else { Some(decode_encoded_words(name)) },
            address: address.to_lowercase(),
        });
    }
    let bare = trim_spaces(value);
    bare.contains('@').then(|| EmailAddress { name: None, address: bare.to_lowercase() })
}

pub fn decode_string(bytes: &[u8], charset: &str) -> String {
    let label = charset.trim().to_ascii_lowercase();
    if matches!(label.as_str(), "utf-8" | "utf8" | "us-ascii" | "ascii" | "") {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    if matches!(label.as_str(), "iso-8859-1" | "latin1" | "iso8859-1" | "latin-1") {
        return encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes).0.into_owned();
    }
    match encoding_rs::Encoding::for_label(label.as_bytes()) {
        Some(enc) => enc.decode(bytes).0.into_owned(),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

pub fn decode_quoted_printable(data: &[u8]) -> Vec<u8> {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'A'..=b'F' => Some(b - b'A' + 10),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while let Some(&b) = data.get(i) {
        if b != b'=' {
            out.push(b);
            i += 1;
            continue;
        }
        let Some(&first) = data.get(i + 1) else { break };
        if first == b'\r' || first == b'\n' {
            i += 2;
            if first == b'\r' && data.get(i) == Some(&b'\n') {
                i += 1;
            }
            continue;
        }
        match (hex(first), data.get(i + 2).copied().and_then(hex)) {
            (Some(h), Some(l)) => {
                out.push(h << 4 | l);
                i += 3;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

fn decode_word(token: &str) -> Option<(String, Vec<u8>)> {
    let mut pieces = token.splitn(3, '?');
    let charset = pieces.next()?;
    let encoding = pieces.next()?.to_ascii_uppercase();
    let payload = pieces.next()?;
    let charset = charset.split('*').next().unwrap_or(charset);
    let bytes = if encoding == "B" {
        let cleaned: String = payload.chars().filter(|c| c.is_ascii_alphanumeric() || "+/=".contains(*c)).collect();
        base64::engine::general_purpose::STANDARD
            .decode(cleaned.as_bytes())
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(cleaned.trim_end_matches('=')))
            .ok()?
    } else if encoding == "Q" {
        decode_quoted_printable(payload.replace('_', " ").as_bytes())
    } else {
        return None;
    };
    Some((charset.to_ascii_lowercase(), bytes))
}

/// RFC 2047. Unlike the Swift original this finds the closing `?=` after the
/// encoding marker (so Q payloads starting with `=` decode) and drops the
/// whitespace between adjacent encoded words.
pub fn decode_encoded_words(input: &str) -> String {
    if !input.contains("=?") {
        return input.to_string();
    }
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    let mut last_was_word = false;
    let mut pending: Option<(String, Vec<u8>)> = None;
    let flush = |pending: &mut Option<(String, Vec<u8>)>, result: &mut String| {
        if let Some((charset, bytes)) = pending.take() {
            result.push_str(&decode_string(&bytes, &charset));
        }
    };
    while let Some(start) = rest.find("=?") {
        let before = rest.get(..start).unwrap_or_default();
        let after = rest.get(start + 2..).unwrap_or_default();
        let end = after
            .find('?')
            .and_then(|a| after.get(a + 1..).and_then(|s| s.find('?')).map(|b| a + 1 + b + 1))
            .and_then(|from| after.get(from..).and_then(|s| s.find("?=")).map(|e| from + e));
        let Some(end) = end else {
            flush(&mut pending, &mut result);
            result.push_str(rest);
            return result;
        };
        let token = after.get(..end).unwrap_or_default();
        let adjacent = last_was_word && before.chars().all(char::is_whitespace);
        if !adjacent {
            flush(&mut pending, &mut result);
            result.push_str(before);
        }
        match decode_word(token) {
            Some((charset, bytes)) => {
                match pending.as_mut() {
                    Some((current, buf)) if *current == charset => buf.extend_from_slice(&bytes),
                    _ => {
                        flush(&mut pending, &mut result);
                        pending = Some((charset, bytes));
                    }
                }
                last_was_word = true;
            }
            None => {
                flush(&mut pending, &mut result);
                result.push_str("=?");
                result.push_str(token);
                result.push_str("?=");
                last_was_word = false;
            }
        }
        rest = after.get(end + 2..).unwrap_or_default();
    }
    flush(&mut pending, &mut result);
    result.push_str(rest);
    result
}

static DATE_COMMENT: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s*\([^)]*\)\s*$").ok());

pub fn parse_date(value: &str) -> Option<i64> {
    let cleaned = match DATE_COMMENT.as_ref() {
        Some(re) => re.replace(value, "").into_owned(),
        None => value.to_string(),
    };
    let cleaned = trim_spaces(&cleaned);
    chrono::DateTime::parse_from_rfc2822(cleaned).ok().map(|d| d.timestamp_millis())
}

fn rx(pattern: &str) -> Option<Regex> {
    RegexBuilder::new(pattern).size_limit(64 << 20).dfa_size_limit(16 << 20).build().ok()
}

static SUBJECT_PREFIX: LazyLock<Option<Regex>> =
    LazyLock::new(|| rx(r"(?i)^\s*((re|fwd?|aw|sv|vs)\s*(\[\d+\])?\s*:\s*)+"));

pub fn normalize_subject(subject: &str) -> String {
    let stripped = match SUBJECT_PREFIX.as_ref() {
        Some(re) => re.replace(subject, "").into_owned(),
        None => subject.to_string(),
    };
    trim_spaces(&stripped).to_string()
}

static CLEAN_PLAIN: LazyLock<Vec<(Option<Regex>, &'static str)>> = LazyLock::new(|| {
    [
        (r"\[\s*([^\]\[]*?)\s*\]\(\s*https?://[^)]{0,800}\)", "$1"),
        (r"\]\(\s*https?://[^)]{0,800}\)", ""),
        (r"\(\s*https?://[^)]{30,800}\)", ""),
        (r"(?m)^[ \t]*[\[\]][ \t]*$", ""),
        (r"<https?://[^>\s]{40,}>", ""),
        (r"(?m)^[ \t]*[-=_*]{8,}[ \t]*$", ""),
        (r"(?m)^[ \t]+", ""),
        (r"[\x{200B}-\x{200D}\x{2060}\x{FEFF}\x{034F}\x{00AD}]", ""),
        (r"(?m)^[ \t]*$\n", "\n"),
        (r"\n{3,}", "\n\n"),
    ]
    .into_iter()
    .map(|(p, r)| (rx(p), r))
    .collect()
});

fn apply(text: String, rules: &[(Option<Regex>, &str)]) -> String {
    let mut t = text;
    for (re, with) in rules {
        if let Some(re) = re {
            t = re.replace_all(&t, *with).into_owned();
        }
    }
    t
}

pub fn clean_plain(text: &str) -> String {
    apply(text.replace("\r\n", "\n"), &CLEAN_PLAIN).trim().to_string()
}

static HTML_TAGS: LazyLock<Vec<(Option<Regex>, &'static str)>> = LazyLock::new(|| {
    [
        (r"(?i)<script[^>]*>[\s\S]*?</script>", ""),
        (r"(?i)<style[^>]*>[\s\S]*?</style>", ""),
        (r"(?i)<br\s*/?>", "\n"),
        (r"(?i)</p\s*>", "\n\n"),
        (r"<[^>]+>", ""),
    ]
    .into_iter()
    .map(|(p, r)| (rx(p), r))
    .collect()
});

static HTML_SPACE: LazyLock<Vec<(Option<Regex>, &'static str)>> =
    LazyLock::new(|| [(r"[ \t]+", " "), (r"\n{3,}", "\n\n")].into_iter().map(|(p, r)| (rx(p), r)).collect());

pub fn html_to_text(html: &str) -> String {
    let mut text = apply(html.to_string(), &HTML_TAGS);
    for (entity, with) in [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&mdash;", "\u{2014}"),
        ("&ndash;", "\u{2013}"),
        ("&amp;", "&"),
    ] {
        if text.contains(entity) {
            text = text.replace(entity, with);
        }
    }
    apply(text, &HTML_SPACE).trim().to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn with_charset(charset: &str, body: &[u8]) -> Vec<u8> {
        let mut raw = format!("Message-ID: <cs@x.test>\r\nContent-Type: text/plain; charset={charset}\r\n\r\n").into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    #[test]
    fn legacy_cjk_charsets_decode() {
        let cases: &[(&str, &[u8], &str)] = &[
            ("ISO-2022-JP", b"\x1b$B$3$s$K$A$O@$3&\x1b(B", "こんにちは世界"),
            ("Shift_JIS", b"\x93\xfa\x96{\x8c\xea\x82\xcc\x83e\x83L\x83X\x83g", "日本語のテキスト"),
            ("GB2312", b"\xd6\xd0\xce\xc4\xd3\xca\xbc\xfe", "中文邮件"),
            ("Big5", b"\xc1c\xc5\xe9\xa4\xa4\xa4\xe5", "繁體中文"),
            ("EUC-KR", b"\xc7\xd1\xb1\xb9\xbe\xee \xb8\xde\xc0\xcf", "한국어 메일"),
        ];
        for (charset, body, want) in cases {
            assert_eq!(parse(&with_charset(charset, body)).text, *want, "{charset}");
        }
    }

    #[test]
    fn mixed_keeps_text_after_an_inline_image() {
        let raw = fixture(
            "Message-ID: <mix@x.test>\r\nContent-Type: multipart/mixed; boundary=b",
            "--b\r\nContent-Type: text/plain\r\n\r\nBefore the picture.\r\n--b\r\nContent-Type: image/png\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\naGVsbG8=\r\n--b\r\nContent-Type: text/plain\r\n\r\nAfter the picture.\r\n--b--\r\n",
        );
        let e = parse(&raw);
        assert_eq!(e.text, "Before the picture.\n\nAfter the picture.");
    }

    #[test]
    fn mixed_html_parts_are_joined_but_alternatives_are_not() {
        let raw = fixture(
            "Message-ID: <mixh@x.test>\r\nContent-Type: multipart/alternative; boundary=a",
            "--a\r\nContent-Type: text/plain\r\n\r\nOne. Two.\r\n--a\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/html\r\n\r\n<p>One.</p>\r\n--m\r\nContent-Type: image/png\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\naGVsbG8=\r\n--m\r\nContent-Type: text/html\r\n\r\n<p>Two.</p>\r\n--m--\r\n--a--\r\n",
        );
        let e = parse(&raw);
        assert_eq!(e.text, "One. Two.");
        assert_eq!(e.html.as_deref(), Some("<p>One.</p><p>Two.</p>"));
        let alt = fixture(
            "Message-ID: <alt@x.test>\r\nContent-Type: multipart/alternative; boundary=a",
            "--a\r\nContent-Type: text/html\r\n\r\n<p>simple</p>\r\n--a\r\nContent-Type: text/html\r\n\r\n<p>rich</p>\r\n--a--\r\n",
        );
        assert_eq!(parse(&alt).html.as_deref(), Some("<p>rich</p>"));
    }

    #[test]
    fn inline_rfc822_shows_headers_and_body_not_source() {
        let raw = fixture(
            "Message-ID: <fwd@x.test>\r\nContent-Type: multipart/mixed; boundary=b",
            "--b\r\nContent-Type: text/plain\r\n\r\nSee below.\r\n--b\r\nContent-Type: message/rfc822\r\n\r\nFrom: Ann <ann@x.test>\r\nSubject: =?utf-8?Q?Caf=C3=A9?=\r\nDate: Tue, 3 Nov 2026 10:00:00 +0000\r\nMessage-ID: <inner@x.test>\r\nContent-Type: text/plain\r\n\r\nInner body.\r\n--b--\r\n",
        );
        let e = parse(&raw);
        assert!(e.text.starts_with("See below.\n\n---------- Forwarded message ----------"), "{}", e.text);
        assert!(e.text.contains("From: Ann <ann@x.test>"));
        assert!(e.text.contains("Subject: Café"));
        assert!(e.text.contains("Date: Tue, 3 Nov 2026 10:00:00 +0000"));
        assert!(e.text.ends_with("Inner body."));
        assert!(!e.text.contains("Message-ID"), "raw source leaked: {}", e.text);
    }

    #[test]
    fn calendar_only_mail_shows_a_summary() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Quarterly review\\, part 2\r\nDTSTART;TZID=Europe/Berlin:20261103T100000\r\nLOCATION:Room 4\r\n  (third floor)\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let raw = fixture("Message-ID: <ics@x.test>\r\nContent-Type: text/calendar; method=REQUEST", ics);
        assert_eq!(
            parse(&raw).text,
            "Calendar invitation\nWhat: Quarterly review, part 2\nWhen: 2026-11-03 10:00 (Europe/Berlin)\nWhere: Room 4 (third floor)"
        );
        assert_eq!(ics_time("20261103T100000Z", None), "2026-11-03 10:00 UTC");
        assert_eq!(ics_time("20261103", None), "2026-11-03");
        assert_eq!(ics_time("junk", None), "junk");
        assert_eq!(ics_summary("not ics"), "not ics");
    }

    fn fixture(headers: &str, body: &str) -> Vec<u8> {
        format!("{headers}\r\n\r\n{body}").into_bytes()
    }

    #[test]
    fn thread_key_prefers_reference_root() {
        let raw = fixture(
            "Message-ID: <c@example.test>\r\nIn-Reply-To: <b@example.test>\r\nReferences: <a@example.test>\r\n <b@example.test>\r\nSubject: Re: Plans",
            "hi",
        );
        let e = parse(&raw);
        assert_eq!(thread_key(&e), "<a@example.test>");
        assert_eq!(e.message_id().as_deref(), Some("<c@example.test>"));
    }

    #[test]
    fn thread_key_matches_swift_rules() {
        let cases: &[(&str, &str)] = &[
            ("Message-ID: <own@x.test>", "<own@x.test>"),
            ("Message-ID: own-no-angles@x.test", "own-no-angles@x.test"),
            ("Message-ID:   <own@x.test>  \r\nIn-Reply-To: junk <p1@x.test> <p2@x.test>", "<p1@x.test>"),
            ("References: <r1@x.test>\r\nReferences: <r2@x.test>\r\nMessage-ID: <m@x.test>", "<r1@x.test>"),
            ("References: <<nested@x.test>>\r\nMessage-ID: <m@x.test>", "<nested@x.test>"),
            ("References: <>\r\nIn-Reply-To: <p@x.test>", "<p@x.test>"),
            ("References: <a b@x.test>", "<a b@x.test>"),
            ("References:\r\n\t<folded@x.test>", "<folded@x.test>"),
            ("REFERENCES: <upper@x.test>", "<upper@x.test>"),
            ("Subject: Re: RE:  Fwd[2]:  Lunch  ", "subject:Lunch"),
            ("Subject: AW: SV: vs: fw: Hello", "subject:Hello"),
            ("Subject: =?utf-8?Q?Caf=C3=A9?=", "subject:Café"),
            ("X-Other: 1", "subject:"),
        ];
        for (headers, want) in cases {
            let e = parse(&fixture(headers, "body"));
            assert_eq!(thread_key(&e), *want, "headers: {headers}");
        }
    }

    #[test]
    fn lf_only_and_header_folding() {
        let raw = b"Message-ID: <lf@x.test>\nSubject: one\n two\n\nbody text\n";
        let e = parse(raw);
        assert_eq!(e.header("subject"), Some("one two"));
        assert_eq!(thread_key(&e), "<lf@x.test>");
        assert_eq!(e.text, "body text");
    }

    #[test]
    fn multipart_alternative_with_attachment() {
        let raw = fixture(
            "From: \"Ada Example\" <Ada@Example.test>\r\nTo: bob@example.test, \"Last, First\" <c@example.test>\r\nMessage-ID: <mp@x.test>\r\nDate: Tue, 3 Nov 2026 10:00:00 +0000 (UTC)\r\nContent-Type: multipart/mixed; boundary=\"outer\"",
            "--outer\r\nContent-Type: multipart/alternative; boundary=inner\r\n\r\n--inner\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nHello =E2=9C=93\r\n\r\n\r\n\r\nSee [the doc](https://example.test/doc)\r\n--inner\r\nContent-Type: text/html\r\n\r\n<p>Hello &amp; welcome</p><script>x()</script>\r\n--inner--\r\n--outer\r\nContent-Type: image/png; name=\"pic.png\"\r\nContent-Transfer-Encoding: base64\r\n\r\naGVsbG8=\r\n--outer--\r\n",
        );
        let e = parse(&raw);
        assert_eq!(e.text, "Hello ✓\n\nSee the doc");
        assert_eq!(e.html.as_deref(), Some("<p>Hello &amp; welcome</p><script>x()</script>"));
        assert_eq!(e.attachments.len(), 1);
        assert_eq!(e.attachments[0].filename, "pic.png");
        assert_eq!(e.attachments[0].mime_type, "image/png");
        assert_eq!(e.attachments[0].size, 5);
        let from = e.from().unwrap();
        assert_eq!(from.address, "ada@example.test");
        assert_eq!(from.display_name(), "Ada Example");
        let to: Vec<_> = e.addresses("to").into_iter().map(|a| a.address).collect();
        assert_eq!(to, vec!["bob@example.test", "c@example.test"]);
        assert_eq!(e.date_millis, Some(1_793_700_000_000));
    }

    #[test]
    fn html_only_latin1() {
        let mut raw = b"Message-ID: <h@x.test>\r\nContent-Type: text/html; charset=iso-8859-1\r\n\r\n<div>Caf".to_vec();
        raw.push(0xE9);
        raw.extend_from_slice(b"<br>line&nbsp;two</div><p>para</p>  <style>p{}</style>\r\n");
        let e = parse(&raw);
        assert!(e.html.as_deref().unwrap().starts_with("<div>Caf\u{e9}"));
        assert_eq!(e.text, "Caf\u{e9}\nline twopara");
    }

    #[test]
    fn single_part_plain_is_trimmed_not_cleaned() {
        let e = parse(&fixture("Message-ID: <p@x.test>", "  [x](https://example.test/a)\r\n\r\n\r\n\r\nend  "));
        assert_eq!(e.text, "[x](https://example.test/a)\r\n\r\n\r\n\r\nend");
    }

    #[test]
    fn encoded_words() {
        assert_eq!(decode_encoded_words("=?UTF-8?B?w6l0w6k=?="), "été");
        assert_eq!(decode_encoded_words("=?utf-8?q?a_b?= =?utf-8?q?_c?="), "a b c");
        assert_eq!(decode_encoded_words("=?utf-8?Q?=E2=80=99?="), "\u{2019}");
        assert_eq!(decode_encoded_words("plain =?broken"), "plain =?broken");
        assert_eq!(decode_encoded_words("x =?iso-8859-1?q?caf=E9?= y"), "x café y");
    }

    #[test]
    fn multibyte_split_across_encoded_words() {
        assert_eq!(decode_encoded_words("=?UTF-8?B?w6k=?= =?UTF-8?B?w6k=?="), "éé");
        assert_eq!(decode_encoded_words("=?utf-8?B?8J+Y?=\r\n =?UTF-8?B?gA==?= ok"), "\u{1F600} ok");
        assert_eq!(decode_encoded_words("=?utf-8?Q?=E2=80?= =?utf-8?Q?=99s?="), "\u{2019}s");
        assert_eq!(decode_encoded_words("=?utf-8?Q?a?= =?iso-8859-1?Q?=E9?="), "aé");
        assert_eq!(decode_encoded_words("=?utf-8?Q?a?= mid =?utf-8?Q?b?="), "a mid b");
    }

    #[test]
    fn latin1_means_windows_1252() {
        assert_eq!(decode_string(&[0x93, b'h', b'i', 0x94, 0x80], "iso-8859-1"), "\u{201C}hi\u{201D}\u{20AC}");
        assert_eq!(decode_encoded_words("=?ISO-8859-1?Q?=93ok=94?="), "\u{201C}ok\u{201D}");
        let raw = b"Subject: caf\xe9\r\nFrom: Z\xc3\xb6e <z@example.test>\r\n\r\nbody";
        let e = parse(raw);
        assert_eq!(e.subject().as_deref(), Some("caf\u{e9}"));
        assert_eq!(e.from().unwrap().display_name(), "Z\u{f6}e");
    }

    #[test]
    fn garbage_never_panics() {
        for raw in [
            &b""[..],
            b"\r\n\r\n",
            b"Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\n--x--",
            b"Content-Type: multipart/mixed\r\n\r\nno boundary",
            b"Content-Transfer-Encoding: base64\r\n\r\n!!!!",
            b"Subject: =?\r\n\r\n=",
            b"From: <>, \"\r\n\r\n",
            &[0xff, 0xfe, b':', b'\n', b'\n', 0x80],
        ] {
            let e = parse(raw);
            let _ = thread_key(&e);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod swift_parity {
    use super::*;
    use ::core::prelude::v1::test;

    /// expected.json was produced by the original Swift MIME parser (since
    /// removed from the repo) run against the .eml corpus beside it.
    #[test]
    fn thread_keys_and_bodies_match_swift() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/swift-parity");
        let expected: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(dir.join("expected.json")).unwrap()).unwrap();
        assert!(expected.len() > 30);
        let mut body_mismatches = Vec::new();
        for case in &expected {
            let file = case["file"].as_str().unwrap();
            let e = parse(&std::fs::read(dir.join(file)).unwrap());
            assert_eq!(thread_key(&e), case["threadKey"].as_str().unwrap(), "thread key for {file}");
            assert_eq!(e.message_id().as_deref(), case["messageID"].as_str(), "message id for {file}");
            let atts: Vec<String> =
                e.attachments.iter().map(|a| format!("{}|{}|{}", a.filename, a.mime_type, a.size)).collect();
            let want_atts: Vec<String> =
                case["attachments"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
            assert_eq!(atts, want_atts, "attachments for {file}");
            if e.text != case["text"].as_str().unwrap() {
                body_mismatches.push((file.to_string(), e.text.clone(), case["text"].as_str().unwrap().to_string()));
            }
        }
        assert!(body_mismatches.is_empty(), "{body_mismatches:#?}");
    }
}
