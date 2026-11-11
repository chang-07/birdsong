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

pub fn split_reply(body: &str) -> (Option<&str>, &str) {
    let Some(rest) = body.strip_prefix(REPLY_MARKER) else { return (None, body) };
    match rest.split_once('\n') {
        Some((q, t)) => (Some(q), t),
        None => (None, body),
    }
}
