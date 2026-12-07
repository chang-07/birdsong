//! Lean IMAP fetches. Instead of downloading whole messages, read BODYSTRUCTURE,
//! download the header and the text parts, and rebuild a message that
//! [`crate::mime::parse_lean`] reads exactly like the original: the same text, HTML
//! and attachment list, without the attachment bytes. An attachment's size rides in a
//! [`crate::mime::LEAN_SIZE_HEADER`] header on its (empty) part.

use std::collections::HashMap;

use crate::imap::ImapLine;
use crate::mime::LEAN_SIZE_HEADER;

/// One parsed IMAP value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Nil,
    Str(Vec<u8>),
    Atom(String),
    List(Vec<Value>),
}

impl Value {
    fn text(&self) -> Option<String> {
        match self {
            Self::Str(b) => Some(String::from_utf8_lossy(b).into_owned()),
            Self::Atom(a) => Some(a.clone()),
            _ => None,
        }
    }

    fn list(&self) -> Option<&[Value]> {
        match self {
            Self::List(l) => Some(l),
            _ => None,
        }
    }

    fn num(&self) -> Option<u64> {
        self.text()?.parse().ok()
    }

    fn into_bytes(self) -> Option<Vec<u8>> {
        match self {
            Self::Nil => Some(Vec::new()),
            Self::Str(b) => Some(b),
            Self::Atom(a) => Some(a.into_bytes()),
            Self::List(_) => None,
        }
    }
}

const MAX_NESTING: usize = 64;

struct Tokens<'a> {
    text: &'a [u8],
    pos: usize,
    literals: std::vec::IntoIter<(usize, Vec<u8>)>,
    next: Option<(usize, Vec<u8>)>,
}

impl<'a> Tokens<'a> {
    fn new(text: &'a str, at: Vec<usize>, literals: Vec<Vec<u8>>) -> Self {
        let mut literals: Vec<(usize, Vec<u8>)> = at.into_iter().zip(literals).collect();
        literals.sort_by_key(|(at, _)| *at);
        let mut literals = literals.into_iter();
        let next = literals.next();
        Self { text: text.as_bytes(), pos: 0, literals, next }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    fn skip_spaces(&mut self) {
        while self.peek() == Some(b' ') {
            self.pos += 1;
        }
    }

    /// A literal that sits at the cursor, past nothing but spaces.
    fn literal_here(&mut self) -> Option<Vec<u8>> {
        let at = self.next.as_ref()?.0;
        let gap = self.text.get(self.pos..at)?;
        if !gap.iter().all(|b| *b == b' ') {
            return None;
        }
        self.pos = at;
        let (_, bytes) = std::mem::replace(&mut self.next, self.literals.next())?;
        Some(bytes)
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_NESTING {
            return None;
        }
        if let Some(bytes) = self.literal_here() {
            return Some(Value::Str(bytes));
        }
        self.skip_spaces();
        match self.peek()? {
            b'(' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    if let Some(bytes) = self.literal_here() {
                        items.push(Value::Str(bytes));
                        continue;
                    }
                    self.skip_spaces();
                    match self.peek()? {
                        b')' => {
                            self.pos += 1;
                            return Some(Value::List(items));
                        }
                        _ => items.push(self.value(depth + 1)?),
                    }
                }
            }
            b'"' => {
                self.pos += 1;
                let mut out = Vec::new();
                loop {
                    let b = self.peek()?;
                    self.pos += 1;
                    match b {
                        b'"' => return Some(Value::Str(out)),
                        b'\\' => {
                            out.push(self.peek()?);
                            self.pos += 1;
                        }
                        _ => out.push(b),
                    }
                }
            }
            b')' => None,
            _ => {
                let start = self.pos;
                let mut brackets = 0usize;
                while let Some(b) = self.peek() {
                    match b {
                        b'[' => brackets += 1,
                        b']' => brackets = brackets.saturating_sub(1),
                        b' ' | b'(' | b')' if brackets == 0 => break,
                        _ => {}
                    }
                    self.pos += 1;
                }
                let atom = String::from_utf8_lossy(self.text.get(start..self.pos)?).into_owned();
                if atom.is_empty() {
                    return None;
                }
                Some(if atom.eq_ignore_ascii_case("NIL") { Value::Nil } else { Value::Atom(atom) })
            }
        }
    }
}

/// The items of one `* n FETCH (...)` response, keyed by upper-cased item name with
/// `.PEEK` dropped (`BODY[1.MIME]`, `BODYSTRUCTURE`, `UID`).
#[derive(Debug, Default)]
pub struct FetchItems {
    pub uid: Option<u32>,
    pub flags: Option<Vec<String>>,
    pub items: HashMap<String, Value>,
}

/// `None` when the line is not a FETCH response or does not parse.
pub fn parse_fetch_line(mut line: ImapLine) -> Option<FetchItems> {
    let rest = line.text.strip_prefix("* ")?;
    let (_, after) = rest.split_once(' ')?;
    if !after.get(..6)?.eq_ignore_ascii_case("FETCH ") {
        return None;
    }
    let start = line.text.len() - after.len() + 6;
    let (at, literals) = (std::mem::take(&mut line.literal_at), std::mem::take(&mut line.literals));
    let mut tokens = Tokens::new(&line.text, at, literals);
    tokens.pos = start;
    let Value::List(list) = tokens.value(0)? else { return None };
    let mut out = FetchItems::default();
    let mut it = list.into_iter();
    while let Some(key) = it.next() {
        let Value::Atom(key) = key else { return None };
        let value = it.next()?;
        let key = key.to_ascii_uppercase().replace(".PEEK", "");
        match key.as_str() {
            "UID" => out.uid = Some(u32::try_from(value.num()?).ok()?),
            "FLAGS" => out.flags = Some(value.list()?.iter().filter_map(Value::text).collect()),
            _ => {
                out.items.insert(key, value);
            }
        }
    }
    Some(out)
}

/// A message's MIME tree as BODYSTRUCTURE describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Multi { children: Vec<Part>, boundary: Option<String> },
    Leaf { mime: String, encoding: String, size: u64, attachment: bool },
}

pub fn parse_structure(v: &Value) -> Option<Part> {
    structure(v, 0)
}

fn structure(v: &Value, depth: usize) -> Option<Part> {
    if depth > MAX_NESTING {
        return None;
    }
    let l = v.list()?;
    if matches!(l.first(), Some(Value::List(_))) {
        let n = l.iter().take_while(|x| matches!(x, Value::List(_))).count();
        let children = l.get(..n)?.iter().map(|c| structure(c, depth + 1)).collect::<Option<Vec<_>>>()?;
        // After the children: subtype, then (extension data) the parameter list.
        let boundary = l.get(n + 1).and_then(Value::list).and_then(|p| param(p, "boundary"));
        return Some(Part::Multi { children, boundary });
    }
    let ctype = l.first()?.text()?.to_ascii_lowercase();
    let subtype = l.get(1)?.text()?.to_ascii_lowercase();
    let encoding = l.get(5)?.text().unwrap_or_default().to_ascii_lowercase();
    let size = l.get(6)?.num()?;
    let mime = format!("{ctype}/{subtype}");
    // Extension data starts after the type-specific fields: lines for text, and
    // envelope + body + lines for an encapsulated message.
    let ext = match ctype.as_str() {
        "text" => 8,
        "message" if subtype == "rfc822" || subtype == "global" => 10,
        _ => 7,
    };
    let attachment = l
        .get(ext + 1)
        .and_then(Value::list)
        .and_then(|d| d.first())
        .and_then(Value::text)
        .is_some_and(|d| d.to_ascii_lowercase().starts_with("attachment"));
    Some(Part::Leaf { mime, encoding, size, attachment })
}

fn param(list: &[Value], name: &str) -> Option<String> {
    list.chunks(2).find(|kv| kv.first().and_then(Value::text).is_some_and(|k| k.eq_ignore_ascii_case(name)))?.get(1)?.text()
}

/// Whether a part's bytes can change what the parser reads from the message. Anything
/// else is either an attachment or a binary part, whose content the reader ignores.
fn keep(mime: &str, attachment: bool) -> bool {
    !attachment && (mime.starts_with("text/") || mime == "message/rfc822" || mime == "message/global")
}

/// The FETCH items for a lean download, and how many bytes they leave on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub items: Vec<String>,
    pub skipped: u64,
}

/// `None` for a single-part message, which is read whole.
pub fn plan(root: &Part) -> Option<Plan> {
    let Part::Multi { children, boundary } = root else { return None };
    boundary.as_ref()?;
    let mut plan = Plan { items: vec!["BODY.PEEK[HEADER]".into()], skipped: 0 };
    plan_children(children, "", &mut plan)?;
    Some(plan)
}

fn section(prefix: &str, i: usize) -> String {
    if prefix.is_empty() { (i + 1).to_string() } else { format!("{prefix}.{}", i + 1) }
}

fn plan_children(children: &[Part], prefix: &str, plan: &mut Plan) -> Option<()> {
    for (i, child) in children.iter().enumerate() {
        let s = section(prefix, i);
        plan.items.push(format!("BODY.PEEK[{s}.MIME]"));
        match child {
            Part::Multi { children, boundary } => {
                boundary.as_ref()?;
                plan_children(children, &s, plan)?;
            }
            Part::Leaf { mime, attachment, size, .. } => {
                if keep(mime, *attachment) {
                    plan.items.push(format!("BODY.PEEK[{s}]"));
                } else {
                    plan.skipped = plan.skipped.saturating_add(*size);
                }
            }
        }
    }
    Some(())
}

/// Decoded size of a transfer-encoded body, as the parser would count it. Base64 is
/// estimated from the usual 76-character lines.
pub fn decoded_size(encoding: &str, octets: u64) -> u64 {
    if encoding != "base64" {
        return octets;
    }
    let lines = (octets + 2).div_ceil(78).max(1);
    octets.saturating_sub(2 * (lines - 1)) / 4 * 3
}

/// Rebuilds the message from the sections a [`plan`] fetched. `None` if any is missing.
pub fn rebuild(root: &Part, sections: &mut HashMap<String, Value>) -> Option<Vec<u8>> {
    let Part::Multi { children, boundary } = root else { return None };
    let mut out = header_block(take(sections, "HEADER")?, None);
    rebuild_children(children, boundary.as_deref()?, "", sections, &mut out)?;
    Some(out)
}

fn take(sections: &mut HashMap<String, Value>, name: &str) -> Option<Vec<u8>> {
    sections.remove(&format!("BODY[{name}]"))?.into_bytes()
}

/// A header block ending in exactly one blank line, with the lean size header added.
fn header_block(mut header: Vec<u8>, size: Option<u64>) -> Vec<u8> {
    while matches!(header.last(), Some(b'\r' | b'\n')) {
        header.pop();
    }
    if !header.is_empty() {
        header.extend_from_slice(b"\r\n");
    }
    if let Some(n) = size {
        header.extend_from_slice(format!("{LEAN_SIZE_HEADER}: {n}\r\n").as_bytes());
    }
    header.extend_from_slice(b"\r\n");
    header
}

fn rebuild_children(
    children: &[Part],
    boundary: &str,
    prefix: &str,
    sections: &mut HashMap<String, Value>,
    out: &mut Vec<u8>,
) -> Option<()> {
    for (i, child) in children.iter().enumerate() {
        let s = section(prefix, i);
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        let mime = take(sections, &format!("{s}.MIME"))?;
        match child {
            Part::Multi { children, boundary } => {
                out.extend(header_block(mime, None));
                rebuild_children(children, boundary.as_deref()?, &s, sections, out)?;
            }
            Part::Leaf { mime: kind, encoding, size, attachment } => {
                if keep(kind, *attachment) {
                    out.extend(header_block(mime, None));
                    out.extend(take(sections, &s)?);
                } else {
                    out.extend(header_block(mime, Some(decoded_size(encoding, *size))));
                }
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Some(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;

    fn line(text: &str) -> ImapLine {
        ImapLine { text: text.into(), ..Default::default() }
    }

    #[test]
    fn fetch_items_with_literals_and_quoted_strings() {
        let text = "* 3 FETCH (UID 9 FLAGS (\\Seen $Junk) BODY[1.MIME]  BODY[HEADER] \"a\\\"b\" BODY[2] NIL)";
        let l = ImapLine {
            text: text.into(),
            literals: vec![b"Content-Type: text/plain\r\n\r\n".to_vec()],
            literal_at: vec![text.find("BODY[1.MIME] ").unwrap() + 13],
        };
        let f = parse_fetch_line(l).unwrap();
        assert_eq!(f.uid, Some(9));
        assert_eq!(f.flags.unwrap(), vec!["\\Seen", "$Junk"]);
        assert_eq!(f.items["BODY[1.MIME]"], Value::Str(b"Content-Type: text/plain\r\n\r\n".to_vec()));
        assert_eq!(f.items["BODY[HEADER]"], Value::Str(b"a\"b".to_vec()));
        assert_eq!(f.items["BODY[2]"], Value::Nil);
        assert!(parse_fetch_line(line("* 3 EXISTS")).is_none());
        assert!(parse_fetch_line(line("* 3 FETCH (UID")).is_none());
        assert!(parse_fetch_line(line("* 3 FETCH (UID 1 FLAGS")).is_none());
        let deep = format!("* 1 FETCH (BODYSTRUCTURE {}{})", "(".repeat(500), ")".repeat(500));
        assert!(parse_fetch_line(line(&deep)).is_none());
    }

    #[test]
    fn bodystructure_of_mixed_alternative_with_pdf() {
        let l = line(
            "* 1 FETCH (UID 4 BODYSTRUCTURE (((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"utf-8\") NIL NIL \"7BIT\" 12 1 NIL NIL NIL NIL)\
             (\"TEXT\" \"HTML\" (\"CHARSET\" \"utf-8\") NIL NIL \"QUOTED-PRINTABLE\" 40 2 NIL NIL NIL NIL) \"ALTERNATIVE\" (\"BOUNDARY\" \"inner\") NIL NIL NIL)\
             (\"APPLICATION\" \"PDF\" (\"NAME\" \"a b.pdf\") NIL NIL \"BASE64\" 78000 NIL (\"ATTACHMENT\" (\"FILENAME\" \"a b.pdf\")) NIL NIL)\
             (\"TEXT\" \"CALENDAR\" NIL NIL NIL \"7BIT\" 300 9 NIL (\"attachment\" NIL) NIL NIL)\
             (\"MESSAGE\" \"RFC822\" NIL NIL NIL \"7BIT\" 500 (NIL NIL NIL NIL NIL NIL NIL NIL NIL NIL) (\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 5 1) 3 NIL NIL NIL NIL)\
             \"MIXED\" (\"BOUNDARY\" \"outer\") NIL NIL NIL))",
        );
        let f = parse_fetch_line(l).unwrap();
        let root = parse_structure(&f.items["BODYSTRUCTURE"]).unwrap();
        let Part::Multi { children, boundary } = &root else { panic!() };
        assert_eq!(boundary.as_deref(), Some("outer"));
        assert_eq!(children.len(), 4);
        assert_eq!(children[1], Part::Leaf { mime: "application/pdf".into(), encoding: "base64".into(), size: 78000, attachment: true });
        let p = plan(&root).unwrap();
        assert_eq!(
            p.items,
            vec![
                "BODY.PEEK[HEADER]",
                "BODY.PEEK[1.MIME]",
                "BODY.PEEK[1.1.MIME]",
                "BODY.PEEK[1.1]",
                "BODY.PEEK[1.2.MIME]",
                "BODY.PEEK[1.2]",
                "BODY.PEEK[2.MIME]",
                "BODY.PEEK[3.MIME]",
                "BODY.PEEK[4.MIME]",
                "BODY.PEEK[4]",
            ]
        );
        assert_eq!(p.skipped, 78_300);
        let single = parse_structure(&Value::List(vec![
            Value::Str(b"TEXT".to_vec()),
            Value::Str(b"PLAIN".to_vec()),
            Value::Nil,
            Value::Nil,
            Value::Nil,
            Value::Str(b"7BIT".to_vec()),
            Value::Atom("3".into()),
            Value::Atom("1".into()),
        ]))
        .unwrap();
        assert!(plan(&single).is_none());
    }

    #[test]
    fn garbage_never_panics() {
        let samples = [
            "* 1 FETCH (BODYSTRUCTURE (\"TEXT\"))",
            "* 1 FETCH (BODYSTRUCTURE ((\"TEXT\" \"PLAIN\") \"MIXED\"))",
            "* 1 FETCH (BODYSTRUCTURE (() \"MIXED\" (\"BOUNDARY\")))",
            "* 1 FETCH (UID x BODYSTRUCTURE NIL)",
            "* 1 FETCH (\"UID\" 4)",
            "* 1 FETCH (BODY[1.MIME] \"unterminated",
            "* 1 FETCH (BODY[ ]] [[ ) ))",
            "* 1 FETCH ",
            "* FETCH (UID 1)",
        ];
        for s in samples {
            for cut in 0..=s.len() {
                let Some(text) = s.get(..cut) else { continue };
                let l = ImapLine { text: text.into(), literals: vec![b"x".to_vec()], literal_at: vec![cut / 2] };
                if let Some(f) = parse_fetch_line(l)
                    && let Some(v) = f.items.get("BODYSTRUCTURE")
                    && let Some(p) = parse_structure(v)
                {
                    let _ = plan(&p);
                    let _ = rebuild(&p, &mut HashMap::new());
                }
            }
        }
    }

    #[test]
    fn base64_size_estimate() {
        for decoded in [0u64, 3, 57, 600, 30_000, 1_000_002] {
            let chars = decoded.div_ceil(3) * 4;
            let lines = chars.div_ceil(76).max(1);
            let octets = chars + 2 * (lines - 1);
            let est = decoded_size("base64", octets);
            assert!(est.abs_diff(decoded) <= 2, "{decoded} -> {est}");
        }
        assert_eq!(decoded_size("7bit", 10), 10);
    }
}
