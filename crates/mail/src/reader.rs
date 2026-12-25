//! Turns an email's HTML into the small, flat HTML the thread view can lay out.
//!
//! Mail is built from nested layout tables, spacer images and hidden preview text. The
//! thread view draws every `<table>` as a grid with each cell as one run of text, so raw
//! mail shows up as a single wall of text in a box. Here layout tables become paragraphs,
//! hidden and decorative parts go, and only real data tables stay tables. Remote images
//! are never fetched: that would tell the sender the mail was opened.

use std::collections::HashMap;
use std::rc::Rc;

use html5ever::tendril::TendrilSink;
use html5ever::{Attribute, ParseOpts, parse_document};
use markup5ever_rcdom::{Node, NodeData, RcDom};

/// HTML longer than this is shown as the message's plain text instead.
pub const MAX_HTML: usize = 512 * 1024;
/// Open-tag nesting past this is shown as plain text: html5ever's parse time grows with
/// the square of nesting depth, so one crafted mail could hold a core for minutes.
pub const MAX_TAG_DEPTH: usize = 512;
/// More tags than this is shown as plain text, for the same reason.
pub const MAX_TAGS: usize = 20_000;
/// Real mail nests a few dozen deep; anything past this is dropped, not recursed into.
const MAX_DEPTH: usize = 256;
/// A table row whose cells are all short reads better on one line ("Total · $12.00").
const ROW_JOIN_MAX: usize = 110;
/// With less text than this, the images' descriptions are the message.
const SPARSE_TEXT: usize = 60;
const SEPARATOR: &str = " · ";

/// `html` reduced to headings, paragraphs, lists, quotes, links and data tables, or
/// `None` when nothing readable is left and the plain text body should be shown.
pub fn readable(html: &str) -> Option<String> {
    if html.len() > MAX_HTML || too_complex(html) {
        return None;
    }
    let dom = parse_document(RcDom::default(), ParseOpts::default()).one(html);
    let mut r = Reader::default();
    r.children(&dom.document, &Marks::default(), 0);
    r.flush();
    if r.text_len < SPARSE_TEXT {
        let mut with_alts = Reader { all_alts: true, ..Default::default() };
        with_alts.children(&dom.document, &Marks::default(), 0);
        with_alts.flush();
        r = with_alts;
    }
    (r.text_len > 0).then(|| r.blocks.concat())
}

/// Elements that never take children, so their start tags do not nest.
const VOID: [&str; 16] =
    ["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr", "keygen", "frame"];
/// Elements the parser closes when a sibling of the same kind starts, so a run of them
/// unclosed (as mail often writes `<p>`, `<li>` and `<td>`) does not nest.
const SELF_CLOSING_SIBLINGS: [&str; 10] = ["p", "li", "td", "th", "tr", "option", "dt", "dd", "thead", "tbody"];

/// A linear pre-scan, before any parsing, for HTML that would take the parser too long:
/// open-tag nesting deeper than [`MAX_TAG_DEPTH`] or more than [`MAX_TAGS`] tags. The
/// depth is approximate (start tags minus end tags, ignoring void elements, `/>` and
/// elements that close on a sibling), which is enough to catch hostile input.
fn too_complex(html: &str) -> bool {
    let b = html.as_bytes();
    let (mut depth, mut tags) = (0usize, 0usize);
    let mut i = 0;
    while let Some(off) = b.get(i..).and_then(|rest| rest.iter().position(|&c| c == b'<')) {
        i += off + 1;
        match b.get(i) {
            Some(b'!') => {
                // Comment, doctype or CDATA: skip to its end.
                let end = if b.get(i..i + 3) == Some(b"!--") { "-->" } else { ">" };
                match html.get(i..).and_then(|r| r.find(end)) {
                    Some(e) => i += e + end.len(),
                    None => break,
                }
            }
            Some(b'/') => {
                tags += 1;
                let name = tag_name(b, i + 1);
                if !VOID.contains(&name.as_str()) && !SELF_CLOSING_SIBLINGS.contains(&name.as_str()) {
                    depth = depth.saturating_sub(1);
                }
            }
            Some(c) if c.is_ascii_alphabetic() => {
                tags += 1;
                let name = tag_name(b, i);
                // Stop at the next `<` too, so each byte is looked at a bounded number of times.
                let close = b.get(i..).and_then(|r| r.iter().position(|&c| c == b'>' || c == b'<')).map(|p| i + p);
                let self_closed = close.is_some_and(|p| b.get(p) == Some(&b'>') && b.get(p - 1) == Some(&b'/'));
                if !self_closed && !VOID.contains(&name.as_str()) && !SELF_CLOSING_SIBLINGS.contains(&name.as_str()) {
                    depth += 1;
                    if depth > MAX_TAG_DEPTH {
                        return true;
                    }
                }
                // Script and style content is text, not tags.
                if matches!(name.as_str(), "script" | "style") {
                    let end = format!("</{name}");
                    match find_ignore_case(b, i, end.as_bytes()) {
                        Some(e) => i = e,
                        None => break,
                    }
                }
            }
            _ => {}
        }
        if tags > MAX_TAGS {
            return true;
        }
    }
    false
}

/// Where `needle` (lowercase ASCII) next occurs at or after `from`, ignoring ASCII case.
fn find_ignore_case(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle)).map(|p| from + p)
}

/// The lowercased tag name starting at `at` (letters, digits, `-` and `:`), at most 16 bytes.
fn tag_name(b: &[u8], at: usize) -> String {
    b.get(at..)
        .unwrap_or_default()
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b':'))
        .take(16)
        .map(|c| char::from(c.to_ascii_lowercase()))
        .collect()
}

/// Inline formatting in force at a point in the tree. It is carried down instead of
/// being emitted in place because mail wraps blocks in inline tags (`<a><table>…`).
#[derive(Clone, Default, PartialEq)]
struct Marks {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    pre: bool,
    /// `font-size: 0`, used both for spacing hacks and to hide text; a child may undo it.
    tiny: bool,
    link: Option<Rc<str>>,
}

#[derive(Clone)]
struct Run {
    text: String,
    marks: Marks,
}

#[derive(Default)]
struct Reader {
    /// Finished blocks as HTML.
    blocks: Vec<String>,
    line: Vec<Run>,
    heading: Option<&'static str>,
    text_len: usize,
    /// Show every image's description, not only those that are a link's only content.
    all_alts: bool,
}

impl Reader {
    fn children(&mut self, node: &Rc<Node>, marks: &Marks, depth: usize) {
        if depth >= MAX_DEPTH {
            return;
        }
        for child in node.children.borrow().iter() {
            self.node(child, marks, depth + 1);
        }
    }

    fn node(&mut self, node: &Rc<Node>, marks: &Marks, depth: usize) {
        let (name, attrs) = match &node.data {
            NodeData::Text { contents } => {
                if !marks.tiny {
                    self.text(&contents.borrow(), marks);
                }
                return;
            }
            NodeData::Element { name, attrs, .. } => (&*name.local, attrs.borrow()),
            _ => return,
        };
        let style = Style::of(&attrs);
        if style.hidden || attr(&attrs, "hidden").is_some() {
            return;
        }
        let mut marks = marks.clone();
        style.apply(&mut marks);
        match name {
            "head" | "style" | "script" | "title" | "template" | "svg" | "object" | "video" | "audio" | "iframe" | "select" | "textarea"
            | "input" | "map" => {}
            "br" => self.push("\n", &marks),
            "img" => self.image(&attrs, &marks),
            "b" | "strong" => self.inline(node, Marks { bold: true, ..marks }, depth),
            "i" | "em" | "cite" => self.inline(node, Marks { italic: true, ..marks }, depth),
            "s" | "del" | "strike" => self.inline(node, Marks { strike: true, ..marks }, depth),
            "code" | "tt" | "kbd" => self.inline(node, Marks { code: true, ..marks }, depth),
            "a" => {
                if let Some(href) = attr(&attrs, "href").and_then(safe_link) {
                    marks.link = Some(href.into());
                }
                self.inline(node, marks, depth);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                // Mail sets headings as display type; here they only lead a section.
                let tag = if matches!(name, "h1" | "h2") { "h3" } else { "h4" };
                self.heading = Some(tag);
                // The heading is bold already.
                self.children(node, &Marks { bold: false, ..marks }, depth);
                self.flush();
                self.heading = None;
            }
            "ul" | "ol" => self.list(node, name, &marks, depth),
            "blockquote" => {
                let inner = self.nested(node, &marks, depth);
                if !inner.is_empty() {
                    self.flush();
                    self.blocks.push(format!("<blockquote>{}</blockquote>", inner.concat()));
                }
            }
            "pre" => {
                self.flush();
                self.children(node, &Marks { pre: true, ..marks }, depth);
                self.flush();
            }
            "table" => {
                self.flush();
                if !self.data_table(node, &attrs, &marks, depth) {
                    self.children(node, &marks, depth);
                }
                self.flush();
            }
            "tr" => self.row(node, &marks, depth),
            _ if is_inline(name) => self.inline(node, marks, depth),
            _ => {
                self.flush();
                self.children(node, &marks, depth);
                self.flush();
            }
        }
    }

    fn inline(&mut self, node: &Rc<Node>, marks: Marks, depth: usize) {
        self.children(node, &marks, depth);
    }

    /// The blocks `node` produces on its own, counted towards this reader's text.
    fn nested(&mut self, node: &Rc<Node>, marks: &Marks, depth: usize) -> Vec<String> {
        let mut inner = Reader { all_alts: self.all_alts, ..Default::default() };
        inner.children(node, marks, depth);
        inner.flush();
        self.text_len += inner.text_len;
        inner.blocks
    }

    fn text(&mut self, raw: &str, marks: &Marks) {
        let mut out = String::with_capacity(raw.len());
        for c in raw.chars() {
            match c {
                // Preview-text padding: invisible, and it stops blank lines from folding.
                '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180E}'
                | '\u{200B}' | '\u{200C}' | '\u{200E}' | '\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}' => {}
                '\n' if marks.pre => out.push('\n'),
                '\r' if marks.pre => {}
                c if marks.pre && c.is_whitespace() => out.push('\u{00A0}'),
                c if c.is_whitespace() => {
                    if !out.ends_with(' ') {
                        out.push(' ');
                    }
                }
                c => out.push(c),
            }
        }
        self.push(&out, marks);
    }

    fn push(&mut self, text: &str, marks: &Marks) {
        if text.is_empty() {
            return;
        }
        match self.line.last_mut() {
            Some(last) if last.marks == *marks => last.text.push_str(text),
            _ => self.line.push(Run { text: text.to_string(), marks: marks.clone() }),
        }
    }

    /// Images are not shown. A linked image with nothing else in the link is a button,
    /// so its description stands in for it.
    fn image(&mut self, attrs: &[Attribute], marks: &Marks) {
        let alt = attr(attrs, "alt").map(str::trim).unwrap_or_default();
        let dot = ["width", "height"].iter().any(|k| attr(attrs, k).is_some_and(|v| matches!(v.trim(), "0" | "1" | "0px" | "1px")));
        if alt.len() < 2 || dot || !(self.all_alts || marks.link.is_some()) {
            return;
        }
        let marks = Marks { tiny: false, ..marks.clone() };
        self.text(&format!(" {alt} "), &marks);
    }

    /// Ends the current line of text, as one paragraph per run of blank lines.
    fn flush(&mut self) {
        let line = std::mem::take(&mut self.line);
        let tag = self.heading.unwrap_or("p");
        for (text, html) in paragraphs(line) {
            let block = format!("<{tag}>{html}</{tag}>");
            // Preview text is often repeated right away as the opening line.
            if self.blocks.last() != Some(&block) {
                self.text_len += text;
                self.blocks.push(block);
            }
        }
    }

    fn list(&mut self, node: &Rc<Node>, tag: &str, marks: &Marks, depth: usize) {
        self.flush();
        let mut items = String::new();
        for child in node.children.borrow().iter() {
            let NodeData::Element { attrs, .. } = &child.data else { continue };
            if Style::of(&attrs.borrow()).hidden {
                continue;
            }
            let blocks = self.nested(child, marks, depth + 1);
            if !blocks.is_empty() {
                items.push_str(&format!("<li>{}</li>", blocks.concat()));
            }
        }
        if !items.is_empty() {
            self.blocks.push(format!("<{tag}>{items}</{tag}>"));
        }
    }

    /// One row of a layout table: short cells share a line, longer ones stack.
    fn row(&mut self, node: &Rc<Node>, marks: &Marks, depth: usize) {
        self.flush();
        if depth >= MAX_DEPTH {
            return;
        }
        let mut cells: Vec<Reader> = Vec::new();
        for child in node.children.borrow().iter() {
            let mut cell = Reader { all_alts: self.all_alts, ..Default::default() };
            cell.node(child, marks, depth + 1);
            cell.flush();
            if cell.text_len > 0 {
                cells.push(cell);
            }
        }
        let total: usize = cells.iter().map(|c| c.text_len).sum();
        let one_line = cells.len() > 1 && total <= ROW_JOIN_MAX;
        let parts: Option<Vec<&str>> = one_line
            .then(|| {
                cells
                    .iter()
                    .map(|c| match c.blocks.as_slice() {
                        [only] => only.strip_prefix("<p>").and_then(|b| b.strip_suffix("</p>")).filter(|b| !b.contains("<br>")),
                        _ => None,
                    })
                    .collect()
            })
            .flatten();
        self.text_len += total;
        match parts {
            Some(parts) => {
                let words: Vec<&str> = parts.into_iter().filter(|p| !matches!(*p, "|" | "·" | "•" | "-" | "/")).collect();
                let mut line = String::new();
                for word in words {
                    if !line.is_empty() {
                        // An icon cell belongs to the words after it.
                        line.push_str(if line.chars().any(char::is_alphanumeric) { SEPARATOR } else { " " });
                    }
                    line.push_str(word);
                }
                if !line.is_empty() {
                    self.blocks.push(format!("<p>{line}</p>"));
                }
            }
            None => self.blocks.extend(cells.into_iter().flat_map(|c| c.blocks)),
        }
    }

    /// Emits `node` as a table when it holds data (it has header cells and no tables of
    /// its own); returns false for a layout table.
    fn data_table(&mut self, node: &Rc<Node>, attrs: &[Attribute], marks: &Marks, depth: usize) -> bool {
        if attr(attrs, "role").is_some_and(|r| r.eq_ignore_ascii_case("presentation") || r.eq_ignore_ascii_case("none")) {
            return false;
        }
        let mut rows = Vec::new();
        let mut found = Shape::default();
        collect_rows(node, &mut rows, &mut found, depth);
        if !found.header || found.nested {
            return false;
        }
        let mut out = String::new();
        let mut columns = 0;
        let mut text = 0;
        for row in rows {
            let mut cells = Vec::new();
            for child in row.children.borrow().iter() {
                let NodeData::Element { name, .. } = &child.data else { continue };
                let tag = if &*name.local == "th" { "th" } else { "td" };
                let mut cell = Reader { all_alts: self.all_alts, ..Default::default() };
                cell.children(child, marks, depth + 1);
                let mut inline = String::new();
                cell.flush();
                for b in &cell.blocks {
                    if !inline.is_empty() {
                        inline.push(' ');
                    }
                    inline.push_str(strip_block(b));
                }
                text += cell.text_len;
                // The view skips cells with no content, which would shift the row.
                cells.push(format!("<{tag}>{}</{tag}>", if inline.is_empty() { "\u{00A0}" } else { &inline }));
            }
            if !cells.is_empty() {
                columns = columns.max(cells.len());
                out.push_str(&format!("<tr>{}</tr>", cells.concat()));
            }
        }
        if columns < 2 || text == 0 {
            return false;
        }
        self.text_len += text;
        self.blocks.push(format!("<table><tbody>{out}</tbody></table>"));
        true
    }
}

#[derive(Default)]
struct Shape {
    header: bool,
    nested: bool,
}

fn collect_rows(node: &Rc<Node>, rows: &mut Vec<Rc<Node>>, found: &mut Shape, depth: usize) {
    if depth >= MAX_DEPTH {
        found.nested = true;
        return;
    }
    for child in node.children.borrow().iter() {
        let NodeData::Element { name, .. } = &child.data else { continue };
        match &*name.local {
            "table" | "ul" | "ol" | "blockquote" => found.nested = true,
            "th" => found.header = true,
            "tr" => rows.push(child.clone()),
            _ => {}
        }
        if found.nested {
            return;
        }
        collect_rows(child, rows, found, depth + 1);
    }
}

fn strip_block(block: &str) -> &str {
    ["p", "h3", "h4"]
        .iter()
        .find_map(|t| block.strip_prefix(&format!("<{t}>")).and_then(|b| b.strip_suffix(&format!("</{t}>"))))
        .unwrap_or(block)
}

/// Splits a line at blank lines, trims it, and renders each part: (characters, HTML).
fn paragraphs(line: Vec<Run>) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut current: Vec<Run> = Vec::new();
    // Nothing but spaces since the last line break, so the next break is a blank line.
    let mut fresh = true;
    for run in line {
        let mut rest = run.text.as_str();
        while let Some(i) = rest.find('\n') {
            let (before, after) = rest.split_at(i);
            if !before.trim().is_empty() {
                fresh = false;
            }
            push_run(&mut current, before, &run.marks);
            if fresh {
                finish(&mut current, &mut out);
            } else {
                push_run(&mut current, "\n", &run.marks);
            }
            fresh = true;
            rest = after.get(1..).unwrap_or_default();
        }
        if !rest.trim().is_empty() {
            fresh = false;
        }
        push_run(&mut current, rest, &run.marks);
    }
    finish(&mut current, &mut out);
    out
}

fn push_run(line: &mut Vec<Run>, text: &str, marks: &Marks) {
    // Spaces fold across runs and at the start of a line, as they do in a browser.
    let folded = match line.last() {
        Some(r) if r.text.ends_with([' ', '\n']) => text.trim_start_matches(' '),
        None => text.trim_start_matches(' '),
        _ => text,
    };
    if !folded.is_empty() {
        line.push(Run { text: folded.to_string(), marks: marks.clone() });
    }
}

fn finish(line: &mut Vec<Run>, out: &mut Vec<(usize, String)>) {
    let mut runs = std::mem::take(line);
    annotate_spoofed_links(&mut runs);
    while let Some(last) = runs.last_mut() {
        let kept = last.text.trim_end().len();
        last.text.truncate(kept);
        if kept > 0 {
            break;
        }
        runs.pop();
    }
    if runs.iter().all(|r| r.text.trim().is_empty()) {
        return;
    }
    let chars = runs.iter().map(|r| r.text.trim().chars().count()).sum();
    out.push((chars, runs.iter().map(render).collect()));
}

/// After a link whose visible text names one host but whose target is another, adds the
/// real host in brackets: `https://paypal.com [paypal.com.evil.example]`.
fn annotate_spoofed_links(runs: &mut Vec<Run>) {
    let mut i = 0;
    while let Some(run) = runs.get(i) {
        let Some(href) = run.marks.link.clone() else {
            i += 1;
            continue;
        };
        let mut text = String::new();
        let mut j = i;
        while let Some(r) = runs.get(j).filter(|r| r.marks.link.as_ref() == Some(&href)) {
            text.push_str(&r.text);
            j += 1;
        }
        if let Some(real) = spoofed_host(&text, &href)
            && let Some(last) = runs.get(j - 1)
        {
            let marks = Marks { pre: last.marks.pre, ..Marks::default() };
            runs.insert(j, Run { text: format!(" [{real}]"), marks });
            j += 1;
        }
        i = j;
    }
}

/// The href's host when `text` looks like a URL or host name for a different host.
/// A `www.` prefix and subdomains of the shown host count as the same site.
fn spoofed_host(text: &str, href: &str) -> Option<String> {
    let target = url::Url::parse(href).ok()?;
    if !matches!(target.scheme(), "http" | "https") {
        return None;
    }
    let real = target.host_str()?.to_ascii_lowercase();
    let shown = shown_host(text)?;
    let bare = |h: &str| h.strip_prefix("www.").unwrap_or(h).to_string();
    let (real_bare, shown_bare) = (bare(&real), bare(&shown));
    if real_bare == shown_bare || real_bare.ends_with(&format!(".{shown_bare}")) {
        return None;
    }
    Some(real)
}

/// The host a link's visible text names, if the text is a URL or a bare host name
/// (`https://paypal.com/login`, `www.paypal.com`, `paypal.com`), normalized the way a
/// URL parser would (lowercase, punycode).
fn shown_host(text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() || t.contains(char::is_whitespace) {
        return None;
    }
    let lower = t.to_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")).unwrap_or(&lower);
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = host.split(':').next()?.trim_end_matches('.');
    let (_, tld) = host.rsplit_once('.')?;
    if tld.chars().count() < 2 || !tld.chars().all(char::is_alphabetic) {
        return None;
    }
    if !host.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-')) {
        return None;
    }
    url::Url::parse(&format!("http://{host}/")).ok()?.host_str().map(str::to_ascii_lowercase)
}

fn render(run: &Run) -> String {
    let mut s = escape(&run.text).replace('\n', "<br>");
    if run.text.trim().is_empty() {
        return s;
    }
    let m = &run.marks;
    for (on, tag) in [(m.code, "code"), (m.strike, "s"), (m.italic, "em"), (m.bold, "strong")] {
        if on {
            s = format!("<{tag}>{s}</{tag}>");
        }
    }
    match &m.link {
        Some(href) => format!("<a href=\"{}\">{s}</a>", escape(href)),
        None => s,
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

fn attr<'a>(attrs: &'a [Attribute], name: &str) -> Option<&'a str> {
    attrs.iter().find(|a| &*a.name.local == name).map(|a| &*a.value)
}

fn safe_link(href: &str) -> Option<&str> {
    let href = href.trim();
    let scheme = href.split_once(':')?.0;
    ["http", "https", "mailto", "tel"].iter().any(|s| scheme.eq_ignore_ascii_case(s)).then_some(href)
}

fn is_inline(name: &str) -> bool {
    matches!(
        name,
        "span" | "font" | "u" | "ins" | "small" | "big" | "sub" | "sup" | "abbr" | "acronym" | "label" | "mark" | "q" | "time" | "var" | "samp"
            | "bdi" | "bdo" | "wbr" | "nobr" | "button" | "data" | "dfn" | "picture"
    ) || name.contains(':') // Outlook's <o:p>
}

/// The few inline styles that decide whether and how text is shown.
#[derive(Default)]
struct Style {
    hidden: bool,
    bold: Option<bool>,
    italic: Option<bool>,
    tiny: Option<bool>,
}

impl Style {
    fn of(attrs: &[Attribute]) -> Self {
        let Some(css) = attr(attrs, "style") else { return Self::default() };
        let css = css.to_ascii_lowercase();
        let rules: HashMap<&str, &str> = css
            .split(';')
            .filter_map(|d| d.split_once(':'))
            .map(|(k, v)| (k.trim(), v.trim().trim_end_matches("!important").trim()))
            .collect();
        let get = |k: &str| rules.get(k).copied();
        let zero = |k: &str| get(k).is_some_and(is_zero);
        let clipped = get("overflow").is_some_and(|v| v == "hidden");
        Self {
            hidden: get("display") == Some("none")
                || get("visibility") == Some("hidden")
                || zero("opacity")
                || zero("max-height")
                || (clipped && (zero("height") || zero("max-width"))),
            bold: get("font-weight").map(|v| matches!(v, "bold" | "bolder") || v.parse::<u32>().is_ok_and(|n| n >= 600)),
            italic: get("font-style").map(|v| v == "italic"),
            tiny: get("font-size").map(|v| is_zero(v) || v == "1px"),
        }
    }

    fn apply(&self, marks: &mut Marks) {
        marks.bold = self.bold.unwrap_or(marks.bold);
        marks.italic = self.italic.unwrap_or(marks.italic);
        marks.tiny = self.tiny.unwrap_or(marks.tiny);
    }
}

fn is_zero(v: &str) -> bool {
    v.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%').trim().parse::<f32>().is_ok_and(|n| n == 0.)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::readable;
    use ::core::prelude::v1::test;

    #[test]
    fn pathological_nesting_is_refused_fast() {
        let started = std::time::Instant::now();
        assert_eq!(readable(&"<div>".repeat(100_000)), None);
        assert_eq!(readable(&"<b><i>".repeat(40_000)), None);
        assert_eq!(readable(&"<span>x</span>".repeat(30_000)), None, "too many tags");
        assert_eq!(readable(&"<a".repeat(200_000)), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "took {:?}", started.elapsed());
    }

    #[test]
    fn ordinary_mail_passes_the_pre_scan() {
        assert!(!super::too_complex("<p>one<p>two<li>a<li>b<br><img src=x><hr/><!-- <div><div> --><script>if (a<b) {}</script>"));
        let unclosed_paragraphs = "<p>line".repeat(2_000);
        assert!(!super::too_complex(&unclosed_paragraphs));
        let nested = format!("{}deep{}", "<div>".repeat(200), "</div>".repeat(200));
        assert_eq!(read(&nested), "<p>deep</p>");
        assert!(super::too_complex(&"<div>".repeat(super::MAX_TAG_DEPTH + 1)));
    }

    #[test]
    fn links_that_name_another_host_show_the_real_one() {
        assert_eq!(
            read("<p><a href='https://paypal.com.evil.example/login'>https://paypal.com</a></p>"),
            "<p><a href=\"https://paypal.com.evil.example/login\">https://paypal.com</a> [paypal.com.evil.example]</p>"
        );
        assert_eq!(
            read("<p>Go to <a href='http://203.0.113.9/'><b>www.mybank.example</b></a> now</p>"),
            "<p>Go to <a href=\"http://203.0.113.9/\"><strong>www.mybank.example</strong></a> [203.0.113.9] now</p>"
        );
        // Same site, subdomain, plain words and mailto links stay as they are.
        for html in [
            "<a href='https://www.paypal.com/x'>paypal.com</a>",
            "<a href='https://paypal.com/'>https://www.paypal.com/login</a>",
            "<a href='https://mail.example.com/'>example.com</a>",
            "<a href='https://evil.example/'>Click here</a>",
            "<a href='https://evil.example/'>Version 2.0</a>",
            "<a href='mailto:a@evil.example'>a@paypal.com</a>",
        ] {
            assert!(!read(html).contains(" ["), "{html} -> {}", read(html));
        }
    }

    fn read(html: &str) -> String {
        readable(html).unwrap_or_default()
    }

    #[test]
    fn layout_tables_become_paragraphs() {
        let html = r#"<html><head><title>Sale</title><style>p{}</style></head><body>
          <div style="display:none;max-height:0">Preview text &zwnj;&nbsp;&zwnj;</div>
          <table role="presentation"><tr><td><table><tr><td>
            <h1 style="font-size:40px">Set it <b>once</b></h1>
            <p>First  paragraph.</p><p>Second<br>line.</p>
            <a href="https://example.com/plans"><table><tr><td style="font-weight:700">See the plans</td></tr></table></a>
          </td></tr></table></td></tr></table></body></html>"#;
        assert_eq!(
            read(html),
            "<h3>Set it <strong>once</strong></h3><p>First paragraph.</p><p>Second<br>line.</p>\
             <p><a href=\"https://example.com/plans\"><strong>See the plans</strong></a></p>"
        );
    }

    #[test]
    fn short_cells_share_a_line_and_long_ones_stack() {
        assert_eq!(read("<table><tr><td>Total</td><td>$12.00</td></tr></table>"), "<p>Total · $12.00</p>");
        assert_eq!(read("<table><tr><td>Help</td><td>|</td><td>Privacy</td></tr></table>"), "<p>Help · Privacy</p>");
        assert_eq!(read("<table><tr><td>✓</td><td>Runs daily</td></tr></table>"), "<p>✓ Runs daily</p>");
        let long = "word ".repeat(30);
        let got = read(&format!("<table><tr><td>{long}</td><td>{long}!</td></tr></table>"));
        assert_eq!(got.matches("<p>").count(), 2, "{got}");
    }

    #[test]
    fn data_tables_stay_tables() {
        let got = read("<table><thead><tr><th>Item</th><th>Qty</th></tr></thead><tbody><tr><td><p>Tea</p></td><td></td></tr></tbody></table>");
        assert_eq!(got, "<table><tbody><tr><th>Item</th><th>Qty</th></tr><tr><td>Tea</td><td>\u{a0}</td></tr></tbody></table>");
    }

    #[test]
    fn hidden_text_is_dropped_but_font_size_resets_are_not() {
        let filler = "Visible text that is long enough to stand on its own in this mail.";
        assert_eq!(
            read(&format!(r#"<p>{filler}</p><p style="visibility:hidden">x1</p><div style="height:0px;overflow:hidden">x2</div><p hidden>x3</p>"#)),
            format!("<p>{filler}</p>")
        );
        assert_eq!(read(r#"<div style="font-size:0">gap<span style="font-size:14px">shown</span></div>"#), "<p>shown</p>");
        assert_eq!(read(r#"<p style="max-height:0.5em">kept</p>"#), "<p>kept</p>");
    }

    #[test]
    fn images_are_described_only_when_they_carry_meaning() {
        let filler = "Visible text that is long enough to stand on its own in this mail.";
        let pixel = r#"<img src="https://t.example/open.gif" width="1" height="1" alt="open">"#;
        assert_eq!(read(&format!("<p>{filler}</p><img src=a alt='Hero art'>{pixel}")), format!("<p>{filler}</p>"));
        assert_eq!(
            read(&format!("<p>{filler}</p><a href='https://x.example'><img src=a alt='Shop now'></a>")),
            format!("<p>{filler}</p><p><a href=\"https://x.example\">Shop now</a></p>")
        );
        assert_eq!(read(&format!("<img src=a alt='50% off today'>{pixel}")), "<p>50% off today</p>");
        assert!(!read("<img src='https://x.example/a.png' alt='Hi there'>").contains("img"));
    }

    #[test]
    fn lists_quotes_and_pre_survive() {
        assert_eq!(read("<ul><li>One</li> <li><p>Two</p></li><li></li></ul>"), "<ul><li><p>One</p></li><li><p>Two</p></li></ul>");
        assert_eq!(read("Hi<blockquote>Earlier</blockquote>"), "<p>Hi</p><blockquote><p>Earlier</p></blockquote>");
        assert_eq!(read("<pre>a\n  b</pre>"), "<p>a<br>\u{a0}\u{a0}b</p>");
    }

    #[test]
    fn markup_is_escaped_and_unsafe_links_lose_their_target() {
        assert_eq!(read("<p>1 &lt; 2 &amp; <a href='javascript:x()'>go</a></p>"), "<p>1 &lt; 2 &amp; go</p>");
        assert_eq!(read(r#"<a href='https://x.example/?a=1&amp;b="'>go</a>"#), "<p><a href=\"https://x.example/?a=1&amp;b=&quot;\">go</a></p>");
    }

    #[test]
    fn empty_huge_and_deep_mail_are_safe() {
        assert_eq!(readable("<p> &nbsp; </p><br><br>"), None);
        assert_eq!(readable(&"x".repeat(super::MAX_HTML + 1)), None);
        // Too deep to parse safely: the plain text body is shown instead.
        let deep = format!("<p>top</p>{}deep{}", "<div>".repeat(3_000), "</div>".repeat(3_000));
        assert_eq!(readable(&deep), None);
    }
}
