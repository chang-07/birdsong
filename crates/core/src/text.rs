use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

pub const REPLY_MARKER: &str = "\u{21AA} ";

const SHORTCODES: &[(&str, &str)] = &[
    ("sob", "😭"),
    ("joy", "😂"),
    ("skull", "💀"),
    ("fire", "🔥"),
    ("heart", "❤️"),
    ("red_heart", "❤️"),
    ("thumbsup", "👍"),
    ("+1", "👍"),
    ("thumbsdown", "👎"),
    ("-1", "👎"),
    ("pray", "🙏"),
    ("clap", "👏"),
    ("smile", "😄"),
    ("smiley", "😃"),
    ("grin", "😁"),
    ("laughing", "😆"),
    ("rofl", "🤣"),
    ("wink", "😉"),
    ("blush", "😊"),
    ("heart_eyes", "😍"),
    ("kissing_heart", "😘"),
    ("thinking", "🤔"),
    ("eyes", "👀"),
    ("100", "💯"),
    ("tada", "🎉"),
    ("rocket", "🚀"),
    ("sparkles", "✨"),
    ("star", "⭐"),
    ("ok_hand", "👌"),
    ("wave", "👋"),
    ("muscle", "💪"),
    ("raised_hands", "🙌"),
    ("facepalm", "🤦"),
    ("shrug", "🤷"),
    ("cry", "😢"),
    ("sweat_smile", "😅"),
    ("upside_down", "🙃"),
    ("neutral_face", "😐"),
    ("pensive", "😔"),
    ("rage", "😡"),
    ("angry", "😠"),
    ("scream", "😱"),
    ("flushed", "😳"),
    ("sunglasses", "😎"),
    ("nerd", "🤓"),
    ("smirk", "😏"),
    ("unamused", "😒"),
    ("relieved", "😌"),
    ("sleeping", "😴"),
    ("yum", "😋"),
    ("salute", "🫡"),
    ("white_check_mark", "✅"),
    ("x", "❌"),
    ("warning", "⚠️"),
    ("question", "❓"),
    ("exclamation", "❗"),
    ("point_up", "☝️"),
    ("point_right", "👉"),
    ("point_left", "👈"),
    ("handshake", "🤝"),
    ("moneybag", "💰"),
    ("goat", "🐐"),
    ("cap", "🧢"),
    ("nail_care", "💅"),
    ("melting_face", "🫠"),
    ("pleading_face", "🥺"),
    ("hugging", "🤗"),
    ("partying_face", "🥳"),
    ("zany_face", "🤪"),
    ("yawning_face", "🥱"),
    ("heart_hands", "🫶"),
];

static CODES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| SHORTCODES.iter().copied().collect());

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new($pat).ok());
    };
}

re!(SHORTCODE, r":([a-z0-9_+\-]{1,32}):");
re!(BR, r"(?i)<br\s*/?>");
re!(P_END, r"(?i)</p>\s*");
re!(MX_REPLY, r"(?is)<mx-reply>.*?</mx-reply>");
re!(TAG, r"</?[a-zA-Z][^>]*>");

pub fn emojify(text: &str) -> String {
    let Some(re) = SHORTCODE.as_ref().filter(|_| text.contains(':')) else { return text.to_string() };
    re.replace_all(text, |c: &regex::Captures| {
        let name = c.get(1).map_or("", |m| m.as_str());
        CODES.get(name).map_or_else(|| c.get(0).map_or("", |m| m.as_str()).to_string(), |e| (*e).to_string())
    })
    .into_owned()
}

pub fn plain(text: &str) -> String {
    let text = emojify(text);
    if !text.contains('<') && !text.contains('&') {
        return text;
    }
    let mut s = text;
    for (re, with) in [(&*BR, "\n"), (&*P_END, "\n"), (&*MX_REPLY, ""), (&*TAG, "")] {
        if let Some(re) = re {
            s = re.replace_all(&s, with).into_owned();
        }
    }
    for (k, v) in [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&zwnj;", ""),
        ("&amp;", "&"),
    ] {
        s = s.replace(k, v);
    }
    s.trim().to_string()
}

pub fn with_reply(body: &str, sender: &str, quoted: &str) -> String {
    let snippet = plain(quoted).replace('\n', " ");
    let short = if snippet.chars().count() > 90 {
        format!("{}…", snippet.chars().take(90).collect::<String>())
    } else {
        snippet
    };
    format!("{REPLY_MARKER}{sender}: {short}\n{body}")
}

/// The readable words of a mail's plain text. Some senders put their style sheet, HTML
/// comments, tags and entities in it; a preview must not show those.
pub fn tidy_mail(text: &str) -> std::borrow::Cow<'_, str> {
    let invisible = |c: char| matches!(c, '\u{34F}' | '\u{AD}' | '\u{200B}' | '\u{200C}' | '\u{200E}' | '\u{200F}' | '\u{2060}' | '\u{FEFF}');
    if !text.contains(['<', '{', '&', '\u{200D}']) && !text.contains("/*") && !text.chars().any(invisible) {
        return std::borrow::Cow::Borrowed(text);
    }
    let text = without_rules(&without_tags(&without(&without(text, "<!--", "-->"), "/*", "*/")));
    let text = [("&nbsp;", " "), ("&zwnj;", ""), ("&zwj;", ""), ("&reg;", "®"), ("&copy;", "©"), ("&quot;", "\""), ("&#39;", "'"), ("&lt;", "<"), ("&gt;", ">"), ("&amp;", "&")]
        .iter()
        .fold(text, |t, (from, to)| if t.contains(from) { t.replace(from, to) } else { t });
    let text: String = text.chars().filter(|c| !invisible(*c)).collect();
    // A joiner is part of an emoji, except when it stands alone as padding.
    text.split_whitespace().filter(|w| w.chars().any(|c| c != '\u{200D}')).collect::<Vec<_>>().join(" ").into()
}

/// Drops each part from `open` to `close`. An `open` with no `close` drops the rest.
fn without(text: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(open) {
        out.push_str(before);
        out.push(' ');
        rest = after.split_once(close).map_or("", |(_, tail)| tail);
    }
    out + rest
}

/// Drops HTML tags, but not "<sam@example.org>", "<https://example.org>" or "a < b".
fn without_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('<') {
        out.push_str(before);
        let name = after.strip_prefix('/').unwrap_or(after);
        let word: String = name.chars().take_while(char::is_ascii_alphanumeric).collect();
        let next = name.chars().nth(word.len());
        let tag = word.starts_with(|c: char| c.is_ascii_alphabetic()) && matches!(next, Some('>' | '/') | None) || next.is_some_and(char::is_whitespace) && !word.is_empty();
        match after.split_once('>') {
            Some((_, tail)) if tag => {
                rest = tail;
            }
            _ => {
                out.push('<');
                rest = after;
            }
        }
    }
    out + rest
}

/// Drops style rules, "p, .a:hover { color: red }", with the selector in front.
fn without_rules(text: &str) -> String {
    const TAGS: [&str; 34] = [
        "html", "body", "table", "tbody", "thead", "tr", "td", "th", "div", "p", "span", "a", "strong", "b", "i", "em", "u", "ul", "ol", "li", "h1", "h2",
        "h3", "h4", "h5", "h6", "img", "blockquote", "font", "center", "button", "and", "screen", "only",
    ];
    let selector = |word: &str| {
        let w = word.trim_matches([',', '>', '+', '~']);
        w.is_empty()
            || w.starts_with(['.', '#', '@', '*', '(', '['])
            || w.split(['.', ':', '#', '[']).next().is_some_and(|t| TAGS.contains(&t.to_ascii_lowercase().as_str()))
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        let mut depth = 1;
        let end = after.char_indices().find(|(_, c)| {
            depth += match c {
                '{' => 1,
                '}' => -1,
                _ => 0,
            };
            depth == 0
        });
        let (inside, tail) = match end {
            Some((at, _)) => (after.get(..at).unwrap_or_default(), after.get(at + 1..).unwrap_or_default()),
            None => (after, ""),
        };
        let rule = inside.trim().is_empty() || inside.split_once(':').is_some_and(|(p, _)| {
            let p = p.trim();
            !p.is_empty() && (inside.contains('{') || p.chars().all(|c| c.is_ascii_alphabetic() || c == '-'))
        });
        if !rule {
            out.push_str(before);
            out.push('{');
            rest = after;
            continue;
        }
        let at_rule = ["@media", "@font-face", "@supports", "@import", "@charset", "@keyframes", "@-ms-viewport"].iter().filter_map(|r| before.find(r)).min();
        let mut words = at_rule.and_then(|at| before.get(..at)).unwrap_or(before).trim_end();
        while let Some(last) = words.split_whitespace().next_back() {
            if !selector(last) {
                break;
            }
            words = words.strip_suffix(last).unwrap_or_default().trim_end();
        }
        // Outlook's "96", the screen resolution, comes before the first rule.
        if words.len() < before.trim_end().len() && at_rule.is_none() {
            words = words.strip_suffix("96").map_or(words, str::trim_end);
        }
        out.push_str(words);
        out.push(' ');
        rest = tail;
    }
    out + rest
}

pub fn split_reply(body: &str) -> (Option<&str>, &str) {
    let Some(rest) = body.strip_prefix(REPLY_MARKER) else { return (None, body) };
    match rest.split_once('\n') {
        Some((q, t)) => (Some(q), t),
        None => (None, body),
    }
}

#[cfg(test)]
mod tidy_tests {
    use super::tidy_mail;

    #[test]
    fn previews_do_not_show_a_style_sheet() {
        for (given, want) in [
            ("{    color: inherit !important;}\t\t<!-- paste below -->Dear Sam,\n\nThis email", "Dear Sam, This email"),
            ("Your deposit is now available.\n\n96     td, th, div, p, a, h1 { font-family:\n\"Avenir\"; }  Deposit", "Your deposit is now available. Deposit"),
            ("PIN | KLM\n/* RESET CSS */\n#outlook a {\npadding: 0;\n}\nbody {\nwidth: 100% !important;\n}\n@media only screen and (max-width: 600px) { .x { width: 1px; } }\nHello", "PIN | KLM Hello"),
            ("96 body, table { color: red", ""),
            ("<body></body>   \n[Shop]\nJoin SkyMiles<sup>&reg;</sup> <span style='white-space:nowrap;'>end\nthere!</span>", "[Shop] Join SkyMiles® end there!"),
            ("Stays &amp; Cars&nbsp;\u{200C}\u{200D}\u{FEFF}&nbsp; now", "Stays & Cars now"),
        ] {
            assert_eq!(tidy_mail(given), want, "{given}");
        }
    }

    #[test]
    fn normal_text_stays() {
        for t in [
            "Hi, see you at 5 < 6 and <sam@example.org> or <https://example.org/a>",
            "function f() { return x; }",
            "Family 👨\u{200D}👩\u{200D}👧 photo & more",
            "Bring a, b and {name}",
        ] {
            assert_eq!(tidy_mail(t), t);
        }
    }
}
