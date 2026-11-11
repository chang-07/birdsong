use std::collections::HashMap;
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use birdsong_core::Attachment;
use chrono::{FixedOffset, NaiveDate, TimeZone};
use regex::Regex;

#[derive(Debug, Clone, Default)]
pub struct ParsedEmail {
    pub headers: HashMap<String, Vec<String>>,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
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

    pub fn message_id(&self) -> Option<String> {
        self.header("message-id").and_then(first_angle_address)
    }

    pub fn references(&self) -> Vec<String> {
        angle_addresses(&self.headers.get("references").map(|v| v.join(" ")).unwrap_or_default())
    }

    pub fn subject(&self) -> Option<String> {
        self.header("subject").map(decode_encoded_words)
    }

    pub fn date(&self) -> Option<i64> {
        self.header("date").and_then(parse_date)
    }

    pub fn from(&self) -> Option<EmailAddress> {
        self.addresses("from").into_iter().next()
    }

    pub fn addresses(&self, name: &str) -> Vec<EmailAddress> {
        self.headers.get(&name.to_lowercase()).map(|v| v.iter().flat_map(|h| parse_address_list(h)).collect()).unwrap_or_default()
    }
}

fn swift_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c == ' ' || c == '\t' || (c.is_whitespace() && !c.is_control() && c != '\u{2028}' && c != '\u{2029}'))
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

pub fn parse(data: &[u8]) -> ParsedEmail {
    let mut email = ParsedEmail::default();
    let (head, body) = split_headers_and_body(data);
    email.headers = parse_headers(head);
    let content_type = email.header("content-type").unwrap_or("text/plain").to_string();
    let encoding = email.header("content-transfer-encoding").unwrap_or("7bit").to_string();
    let mut attachments = vec![];
    let mut html = None;
    email.text = extract_text(body, &content_type, &encoding, &mut attachments, &mut html, 0);
    email.attachments = attachments;
    email.html = html;
    email
}

pub fn split_headers_and_body(data: &[u8]) -> (&[u8], &[u8]) {
    for sep in [&b"\r\n\r\n"[..], &b"\n\n"[..]] {
        if let Some(i) = find(data, sep, 0) {
            return (data.get(..i).unwrap_or_default(), data.get(i + sep.len()..).unwrap_or_default());
        }
    }
    (data, &[])
}

pub fn parse_headers(data: &[u8]) -> HashMap<String, Vec<String>> {
    let text = decode_string(data, "utf-8");
    let mut headers: HashMap<String, Vec<String>> = HashMap::new();
    let mut current: Option<(String, String)> = None;
    let flush = |cur: &mut Option<(String, String)>, h: &mut HashMap<String, Vec<String>>| {
        if let Some((n, v)) = cur.take() {
            h.entry(n.to_lowercase()).or_default().push(swift_trim(&v).to_string());
        }
    };
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            if let Some((_, v)) = current.as_mut() {
                v.push(' ');
                v.push_str(swift_trim(line));
            }
            continue;
        }
        flush(&mut current, &mut headers);
        let Some((name, value)) = line.split_once(':') else { continue };
        current = Some((swift_trim(name).to_string(), swift_trim(value).to_string()));
    }
    flush(&mut current, &mut headers);
    headers
}

fn extract_text(
    body: &[u8],
    content_type: &str,
    encoding: &str,
    attachments: &mut Vec<Attachment>,
    html: &mut Option<String>,
    depth: usize,
) -> String {
    let kind = content_type.to_lowercase();
    if kind.starts_with("multipart/") && depth < 24
        && let Some(boundary) = parameter("boundary", content_type).filter(|b| !b.is_empty()) {
            let mut alternatives: Vec<(String, String)> = vec![];
            for part in split_multipart(body, &boundary) {
                let (head, part_body) = split_headers_and_body(part);
                let headers = parse_headers(head);
                let last = |k: &str| headers.get(k).and_then(|v| v.last()).cloned();
                let part_type = last("content-type").unwrap_or_else(|| "text/plain".into());
                let part_encoding = last("content-transfer-encoding").unwrap_or_else(|| "7bit".into());
                let disposition = last("content-disposition").unwrap_or_default();
                let filename = parameter("filename", &disposition).or_else(|| parameter("name", &part_type));
                if disposition.to_lowercase().starts_with("attachment") || filename.is_some() {
                    let mime = part_type.split(';').next().map(|s| swift_trim(s).to_string()).unwrap_or_default();
                    attachments.push(Attachment {
                        filename: decode_encoded_words(filename.as_deref().unwrap_or("attachment")),
                        mime_type: mime,
                        size: decode_body(part_body, &part_encoding).len() as i64,
                        ..Default::default()
                    });
                    continue;
                }
                let text = extract_text(part_body, &part_type, &part_encoding, attachments, html, depth + 1);
                if !text.is_empty() {
                    alternatives.push((part_type.to_lowercase(), text));
                }
            }
            if let Some((_, plain)) = alternatives.iter().find(|a| a.0.starts_with("text/plain")) {
                return clean_plain(plain);
            }
            return alternatives.into_iter().next().map(|a| a.1).unwrap_or_default();
        }
    let decoded = decode_body(body, encoding);
    let charset = parameter("charset", content_type).unwrap_or_else(|| "utf-8".into());
    let text = decode_string(&decoded, &charset);
    if kind.starts_with("text/html") {
        if html.is_none() {
            *html = Some(text.clone());
        }
        return html_to_text(&text);
    }
    text.trim().to_string()
}

pub fn split_multipart<'a>(data: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delimiter = format!("--{boundary}");
    let delimiter = delimiter.as_bytes();
    let mut parts = vec![];
    let mut search = 0;
    let mut part_start: Option<usize> = None;
    while let Some(at) = find(data, delimiter, search) {
        if let Some(start) = part_start {
            let mut end = at;
            if end > start && data.get(end - 1) == Some(&b'\n') {
                end -= 1;
            }
            if end > start && data.get(end - 1) == Some(&b'\r') {
                end -= 1;
            }
            parts.push(data.get(start..end).unwrap_or_default());
        }
        let mut next = at + delimiter.len();
        if data.get(next) == Some(&b'-') && data.get(next + 1) == Some(&b'-') {
            break;
        }
        while matches!(data.get(next), Some(b'\r') | Some(b'\n')) {
            next += 1;
        }
        part_start = Some(next);
        search = next;
    }
    parts
}

static B64: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true),
);

fn base64_lenient(data: &[u8]) -> Option<Vec<u8>> {
    let filtered: Vec<u8> = data.iter().copied().filter(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/').collect();
    B64.decode(filtered).ok()
}

pub fn decode_body(data: &[u8], encoding: &str) -> Vec<u8> {
    match swift_trim(&encoding.to_lowercase()) {
        "base64" => base64_lenient(data).unwrap_or_else(|| data.to_vec()),
        "quoted-printable" => decode_quoted_printable(data),
        _ => data.to_vec(),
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

const CP1252: [u16; 32] = [
    0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0xFFFD, 0x017D,
    0xFFFD, 0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0xFFFD,
    0x017E, 0x0178,
];

const LATIN2_HIGH: [u16; 96] = [
    0x00A0, 0x0104, 0x02D8, 0x0141, 0x00A4, 0x013D, 0x015A, 0x00A7, 0x00A8, 0x0160, 0x015E, 0x0164, 0x0179, 0x00AD, 0x017D, 0x017B,
    0x00B0, 0x0105, 0x02DB, 0x0142, 0x00B4, 0x013E, 0x015B, 0x02C7, 0x00B8, 0x0161, 0x015F, 0x0165, 0x017A, 0x02DD, 0x017E, 0x017C,
    0x0154, 0x00C1, 0x00C2, 0x0102, 0x00C4, 0x0139, 0x0106, 0x00C7, 0x010C, 0x00C9, 0x0118, 0x00CB, 0x011A, 0x00CD, 0x00CE, 0x010E,
    0x0110, 0x0143, 0x0147, 0x00D3, 0x00D4, 0x0150, 0x00D6, 0x00D7, 0x0158, 0x016E, 0x00DA, 0x0170, 0x00DC, 0x00DD, 0x0162, 0x00DF,
    0x0155, 0x00E1, 0x00E2, 0x0103, 0x00E4, 0x013A, 0x0107, 0x00E7, 0x010D, 0x00E9, 0x0119, 0x00EB, 0x011B, 0x00ED, 0x00EE, 0x010F,
    0x0111, 0x0144, 0x0148, 0x00F3, 0x00F4, 0x0151, 0x00F6, 0x00F7, 0x0159, 0x016F, 0x00FA, 0x0171, 0x00FC, 0x00FD, 0x0163, 0x02D9,
];

fn utf8_lossy(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

pub fn decode_string(data: &[u8], charset: &str) -> String {
    match swift_trim(&charset.to_lowercase()) {
        "iso-8859-1" | "latin1" | "iso8859-1" => data.iter().map(|b| char::from(*b)).collect(),
        "iso-8859-2" => data
            .iter()
            .map(|b| match b {
                0xA0..=0xFF => LATIN2_HIGH.get(usize::from(*b - 0xA0)).and_then(|u| char::from_u32(u32::from(*u))).unwrap_or('\u{FFFD}'),
                _ => char::from(*b),
            })
            .collect(),
        "windows-1252" | "cp1252" => data
            .iter()
            .map(|b| match b {
                0x80..=0x9F => CP1252.get(usize::from(*b - 0x80)).and_then(|u| char::from_u32(u32::from(*u))).unwrap_or('\u{FFFD}'),
                _ => char::from(*b),
            })
            .collect(),
        "us-ascii" | "ascii" if data.is_ascii() => utf8_lossy(data),
        "utf-16" => {
            let (be, body) = match data {
                [0xFF, 0xFE, rest @ ..] => (false, rest),
                [0xFE, 0xFF, rest @ ..] => (true, rest),
                _ => (true, data),
            };
            let units: Vec<u16> = body
                .as_chunks::<2>().0.iter()
                .map(|c| {
                    let pair = [c.first().copied().unwrap_or(0), c.get(1).copied().unwrap_or(0)];
                    if be { u16::from_be_bytes(pair) } else { u16::from_le_bytes(pair) }
                })
                .collect();
            match String::from_utf16(&units) {
                Ok(s) if body.len() % 2 == 0 => s,
                _ => utf8_lossy(data),
            }
        }
        _ => utf8_lossy(data),
    }
}

pub fn parameter(name: &str, header: &str) -> Option<String> {
    let want = name.to_lowercase();
    for component in header.split(';').skip(1) {
        let trimmed = swift_trim(component);
        let Some((key, value)) = trimmed.split_once('=') else { continue };
        if swift_trim(key).to_lowercase() != want {
            continue;
        }
        let mut value = swift_trim(value).to_string();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = value.get(1..value.len() - 1).unwrap_or_default().to_string();
        }
        return Some(value);
    }
    None
}

pub fn decode_encoded_words(input: &str) -> String {
    if !input.contains("=?") {
        return input.to_string();
    }
    let mut result = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("=?") {
        result.push_str(rest.get(..start).unwrap_or_default());
        let after = rest.get(start + 2..).unwrap_or_default();
        let Some(end) = after.find("?=") else {
            result.push_str(rest.get(start..).unwrap_or_default());
            return result;
        };
        let token = after.get(..end).unwrap_or_default();
        let pieces: Vec<&str> = token.split('?').collect();
        match pieces.as_slice() {
            [charset, enc, payload @ ..] if !payload.is_empty() => {
                let payload = payload.join("?");
                let bytes = if enc.eq_ignore_ascii_case("B") {
                    base64_lenient(payload.as_bytes())
                } else {
                    Some(decode_quoted_printable(payload.replace('_', " ").as_bytes()))
                };
                match bytes {
                    Some(b) => result.push_str(&decode_string(&b, charset)),
                    None => result.push_str(&format!("=?{token}?=")),
                }
            }
            _ => result.push_str(&format!("=?{token}?=")),
        }
        rest = after.get(end + 2..).unwrap_or_default();
    }
    result.push_str(rest);
    result
}

pub fn parse_address_list(value: &str) -> Vec<EmailAddress> {
    let mut out = vec![];
    let mut current = String::new();
    let mut in_quotes = false;
    let mut in_angles = false;
    let flush = |cur: &mut String, out: &mut Vec<EmailAddress>| {
        let t = swift_trim(cur).to_string();
        cur.clear();
        if !t.is_empty()
            && let Some(a) = parse_single_address(&t) {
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
        && open < close {
            let address = swift_trim(value.get(open + 1..close).unwrap_or_default()).to_string();
            let mut name = swift_trim(value.get(..open).unwrap_or_default()).to_string();
            if name.len() >= 2 && name.starts_with('"') && name.ends_with('"') {
                name = name.get(1..name.len() - 1).unwrap_or_default().to_string();
            }
            if address.is_empty() {
                return None;
            }
            return Some(EmailAddress {
                name: if name.is_empty() { None } else { Some(decode_encoded_words(&name)) },
                address: address.to_lowercase(),
            });
        }
    let bare = swift_trim(value);
    if !bare.contains('@') {
        return None;
    }
    Some(EmailAddress { name: None, address: bare.to_lowercase() })
}

fn first_angle_address(value: &str) -> Option<String> {
    angle_addresses(value).into_iter().next().or_else(|| {
        let t = swift_trim(value);
        if t.is_empty() { None } else { Some(t.to_string()) }
    })
}

pub fn angle_addresses(value: &str) -> Vec<String> {
    let mut out = vec![];
    let mut current: Option<String> = None;
    for c in value.chars() {
        if c == '<' {
            current = Some(String::new());
        } else if c == '>' {
            if let Some(t) = current.take().filter(|t| !t.is_empty()) {
                out.push(format!("<{t}>"));
            }
        } else if let Some(cur) = current.as_mut() {
            cur.push(c);
        }
    }
    out
}

static TRAILING_COMMENT: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s*\([^)]*\)\s*$").ok());

fn zone_offset(z: &str) -> Option<i32> {
    let named = match z.to_ascii_uppercase().as_str() {
        "GMT" | "UT" | "UTC" | "Z" => Some(0),
        "EST" => Some(-5 * 3600),
        "EDT" => Some(-4 * 3600),
        "CST" => Some(-6 * 3600),
        "CDT" => Some(-5 * 3600),
        "MST" => Some(-7 * 3600),
        "MDT" => Some(-6 * 3600),
        "PST" => Some(-8 * 3600),
        "PDT" => Some(-7 * 3600),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    let z = z.strip_prefix("GMT").unwrap_or(z);
    let (sign, digits) = match z.as_bytes().first()? {
        b'+' => (1, z.get(1..)?),
        b'-' => (-1, z.get(1..)?),
        _ => return None,
    };
    let digits: String = digits.chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: i32 = digits.get(..2)?.parse().ok()?;
    let m: i32 = digits.get(2..)?.parse().ok()?;
    Some(sign * (h * 3600 + m * 60))
}

pub fn parse_date(value: &str) -> Option<i64> {
    let cleaned = match TRAILING_COMMENT.as_ref() {
        Some(re) => re.replace(value, "").into_owned(),
        None => value.to_string(),
    };
    let cleaned = swift_trim(&cleaned);
    let rest = match cleaned.split_once(',') {
        Some((day, rest)) if day.trim().len() == 3 && day.trim().chars().all(char::is_alphabetic) => rest,
        Some(_) => return None,
        None => cleaned,
    };
    let parts: Vec<&str> = rest.split_whitespace().collect();
    let [d, mon, y, time, zone] = parts.as_slice() else { return None };
    let day: u32 = d.parse().ok()?;
    let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]
        .iter()
        .position(|m| mon.eq_ignore_ascii_case(m))? as u32
        + 1;
    let year: i32 = y.parse().ok()?;
    let t: Vec<&str> = time.split(':').collect();
    let (hh, mm, ss) = match t.as_slice() {
        [h, m] => (h.parse().ok()?, m.parse().ok()?, 0),
        [h, m, s] => (h.parse().ok()?, m.parse().ok()?, s.parse().ok()?),
        _ => return None,
    };
    let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hh, mm, ss)?;
    let offset = FixedOffset::east_opt(zone_offset(zone)?)?;
    offset.from_local_datetime(&naive).single().map(|d| d.timestamp_millis())
}

struct Rule(Option<Regex>, &'static str);

fn rules(list: &[(&str, &'static str)]) -> Vec<Rule> {
    list.iter().map(|(p, r)| Rule(Regex::new(p).ok(), r)).collect()
}

fn apply(rules: &[Rule], text: String) -> String {
    rules.iter().fold(text, |t, Rule(re, rep)| match re {
        Some(re) => re.replace_all(&t, *rep).into_owned(),
        None => t,
    })
}

static PLAIN_RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    rules(&[
        (r"\[\s*([^\]\[]*?)\s*\]\(\s*https?://[^)]{0,800}\)", "${1}"),
        (r"\]\(\s*https?://[^)]{0,800}\)", ""),
        (r"\(\s*https?://[^)]{30,800}\)", ""),
        (r"(?m)^[ \t]*[\[\]][ \t]*$", ""),
        (r"<https?://[^>\s]{40,}>", ""),
        (r"(?m)^[ \t]*[-=_*]{8,}[ \t]*$", ""),
        (r"(?m)^[ \t]+", ""),
        (r"[\x{200B}-\x{200D}\x{2060}\x{FEFF}\x{034F}\x{00AD}]", ""),
        (r"(?m)^[ \t]*$\n", "\n"),
        (r"\n{3,}", "\n\n"),
    ])
});

pub fn clean_plain(text: &str) -> String {
    apply(&PLAIN_RULES, text.replace("\r\n", "\n")).trim().to_string()
}

static HTML_RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    rules(&[
        (r"(?i)<script[^>]*>[\s\S]*?</script>", ""),
        (r"(?i)<style[^>]*>[\s\S]*?</style>", ""),
        (r"(?i)<br\s*/?>", "\n"),
        (r"(?i)</p\s*>", "\n\n"),
        (r"<[^>]+>", ""),
    ])
});

static HTML_SPACE: LazyLock<Vec<Rule>> = LazyLock::new(|| rules(&[(r"[ \t]+", " "), (r"\n{3,}", "\n\n")]));

pub fn html_to_text(html: &str) -> String {
    let mut text = apply(&HTML_RULES, html.to_string());
    for (e, r) in [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&mdash;", "—"),
        ("&ndash;", "–"),
        ("&amp;", "&"),
    ] {
        text = text.replace(e, r);
    }
    apply(&HTML_SPACE, text).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_prefers_plain() {
        let raw = b"From: \"Ann Lee\" <Ann@Example.com>\r\nTo: me@x.com, Bob <bob@y.com>\r\nSubject: =?utf-8?B?SGVsbG8gw6l0w6k=?=\r\nDate: Tue, 3 Nov 2026 14:05:00 -0500 (EST)\r\nMessage-ID: <abc@x.com>\r\nContent-Type: multipart/mixed; boundary=\"XX\"\r\n\r\n--XX\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nHi =C3=A9t=C3=A9\r\n--XX\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8=\r\n--XX--\r\n";
        let e = parse(raw);
        assert_eq!(e.subject().as_deref(), Some("Hello été"));
        assert_eq!(e.text, "Hi été");
        let from = e.from();
        assert_eq!(from.as_ref().map(|f| f.address.as_str()), Some("ann@example.com"));
        assert_eq!(from.as_ref().map(|f| f.display_name().to_string()).as_deref(), Some("Ann Lee"));
        assert_eq!(e.addresses("to").len(), 2);
        assert_eq!(e.attachments.len(), 1);
        assert_eq!(e.attachments.first().map(|a| a.size), Some(5));
        assert_eq!(e.message_id().as_deref(), Some("<abc@x.com>"));
        assert_eq!(e.date(), Some(1_793_732_700_000));
    }

    #[test]
    fn html_and_garbage() {
        assert_eq!(html_to_text("<p>Hi&nbsp;there</p><script>x</script><br>bye &amp;lt;"), "Hi there\n\n\nbye &lt;".replace("\n\n\n", "\n\n"));
        let _ = parse(&[0xFF, 0xFE, b'\n', b'\n', 0x00]);
        let _ = parse(b"Content-Type: multipart/x; boundary=\"\"\r\n\r\n--");
        assert_eq!(decode_encoded_words("=?bad"), "=?bad");
        assert_eq!(decode_encoded_words("a =?x?q?b_c?= d"), "a b c d");
        assert!(parse_date("nonsense").is_none());
    }
}
