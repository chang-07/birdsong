use std::time::Duration;

use crate::error::{CliError, Res};
use crate::net::{LineConnection, connect};

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

const MAX_BODY: usize = 64 << 20;

struct Url {
    tls: bool,
    host: String,
    port: u16,
    target: String,
}

fn parse_url(url: &str) -> Res<Url> {
    let bad = || CliError(format!("bad URL: {url}"));
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(bad());
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (rest.get(..i).unwrap_or_default(), rest.get(i..).unwrap_or_default()),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.contains(']') || h.ends_with(']') => (h.to_string(), p.parse::<u16>().map_err(|_| bad())?),
        _ => (authority.to_string(), if tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(bad());
    }
    let target = if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
    Ok(Url { tls, host: host.trim_matches(['[', ']']).to_string(), port, target: encode_target(&target) })
}

fn encode_target(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    for b in t.bytes() {
        if b > 0x20 && b < 0x7F && !b"\"<>\\^`{|}".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn query_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$'()*,;:@/?".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn request(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, timeout: Duration) -> Res<Response> {
    let u = parse_url(url)?;
    let stream = connect(&u.host, u.port, u.tls, timeout)?;
    let mut conn = LineConnection::new(stream);
    let default_port = if u.tls { 443 } else { 80 };
    let host_header = if u.port == default_port { u.host.clone() } else { format!("{}:{}", u.host, u.port) };
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nUser-Agent: omnibox\r\n",
        u.target
    );
    for (k, v) in headers {
        if k.contains(['\r', '\n']) || v.contains(['\r', '\n']) {
            return Err(CliError::new("bad header value"));
        }
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if body.is_some() || method == "POST" {
        head.push_str(&format!("Content-Length: {}\r\n", body.map_or(0, <[u8]>::len)));
    }
    head.push_str("\r\n");
    conn.write(&head)?;
    if let Some(b) = body {
        conn.write_bytes(b)?;
    }
    let status_line = conn.read_line()?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| CliError::new("no HTTP response"))?;
    let mut length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let line = conn.read_line()?;
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "content-length" {
                length = v.parse().ok();
            } else if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let body = if method == "HEAD" || status == 204 || status == 304 {
        vec![]
    } else if chunked {
        let mut out = vec![];
        loop {
            let size_line = conn.read_line()?;
            let hex = size_line.split(';').next().unwrap_or_default().trim();
            let size = usize::from_str_radix(hex, 16).map_err(|_| CliError::new("bad chunked response"))?;
            if size == 0 {
                break;
            }
            if out.len().saturating_add(size) > MAX_BODY {
                return Err(CliError::new("response too large"));
            }
            out.extend(conn.read_count(size)?);
            let _ = conn.read_line()?;
        }
        out
    } else if let Some(n) = length {
        if n > MAX_BODY {
            return Err(CliError::new("response too large"));
        }
        conn.read_count(n)?
    } else {
        conn.read_to_end(MAX_BODY)?
    };
    Ok(Response { status, body })
}
