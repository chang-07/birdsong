//! Slack JSON shapes and their mapping to `IncomingMessage`.

use birdsong_core::{Attachment, IncomingMessage, text};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChanKind {
    Im,
    Mpim,
    Private,
    Public,
}

impl ChanKind {
    /// Order of the first sync: direct messages first.
    pub fn priority(self) -> u8 {
        match self {
            Self::Im => 0,
            Self::Mpim => 1,
            Self::Private => 2,
            Self::Public => 3,
        }
    }

    pub fn is_direct(self) -> bool {
        matches!(self, Self::Im | Self::Mpim)
    }
}

/// A conversation the user is in, from `users.conversations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chan {
    pub id: String,
    pub kind: ChanKind,
    /// Channel name; for group DMs Slack's `mpdm-a--b--c-1` name.
    pub name: String,
    /// For a DM: the other person's user ID.
    pub user: Option<String>,
}

impl Chan {
    pub fn from_json(v: &Value) -> Option<Self> {
        let id = v.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_string();
        let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        if flag("is_archived") || v.get("is_user_deleted").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let kind = if flag("is_im") {
            ChanKind::Im
        } else if flag("is_mpim") {
            ChanKind::Mpim
        } else if flag("is_private") || flag("is_group") {
            ChanKind::Private
        } else {
            ChanKind::Public
        };
        Some(Self {
            id,
            kind,
            name: v.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            user: v.get("user").and_then(Value::as_str).map(str::to_string),
        })
    }

    /// The handles in a group DM's name, without the user's own.
    pub fn mpim_handles(&self, me: &str) -> Vec<String> {
        let core = self.name.strip_prefix("mpdm-").unwrap_or(&self.name);
        let core = core.rsplit_once('-').filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit())).map_or(core, |(h, _)| h);
        core.split("--").filter(|h| !h.is_empty() && *h != me).map(str::to_string).collect()
    }

    /// The conversation title. `names` maps a user ID to a display name.
    pub fn title(&self, me_handle: &str, names: &dyn Fn(&str) -> Option<String>) -> String {
        match self.kind {
            ChanKind::Im => self.user.as_deref().map_or_else(|| "Direct message".to_string(), |u| names(u).unwrap_or_else(|| u.to_string())),
            ChanKind::Mpim => {
                let handles = self.mpim_handles(me_handle);
                if handles.is_empty() { "Group message".to_string() } else { handles.join(", ") }
            }
            ChanKind::Private | ChanKind::Public => format!("#{}", self.name),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct SlackFile {
    pub id: String,
    pub name: Option<String>,
    pub title: Option<String>,
    pub mimetype: Option<String>,
    pub size: Option<i64>,
    pub url_private: Option<String>,
    pub permalink: Option<String>,
    pub mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct SlackReaction {
    pub name: String,
    pub count: Option<i64>,
    pub users: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct BotProfile {
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct Edited {
    pub ts: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct SlackMessage {
    pub ts: String,
    pub user: Option<String>,
    pub bot_id: Option<String>,
    pub username: Option<String>,
    pub bot_profile: Option<BotProfile>,
    pub subtype: Option<String>,
    pub text: String,
    pub thread_ts: Option<String>,
    pub reply_count: Option<i64>,
    pub latest_reply: Option<String>,
    pub files: Vec<SlackFile>,
    pub reactions: Vec<SlackReaction>,
    pub edited: Option<Edited>,
    /// Block Kit layout; bots often send only this and no `text`.
    pub blocks: Vec<Value>,
    /// Legacy message attachments, with their own `fallback` text.
    pub attachments: Vec<Value>,
}

/// Subtypes that carry something a person wrote. Joins, topic changes and the
/// like are left out.
const SHOWN_SUBTYPES: &[&str] = &["thread_broadcast", "me_message", "file_share", "bot_message"];

impl SlackMessage {
    pub fn from_json(v: &Value) -> Option<Self> {
        let m: Self = serde_json::from_value(v.clone()).ok()?;
        (!m.ts.is_empty()).then_some(m)
    }

    pub fn list(v: &Value, key: &str) -> Vec<Self> {
        v.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Self::from_json).collect()).unwrap_or_default()
    }

    pub fn shown(&self) -> bool {
        self.subtype.as_deref().is_none_or(|s| SHOWN_SUBTYPES.contains(&s))
    }

    /// A reply inside a thread (not the thread's first message).
    pub fn is_reply(&self) -> bool {
        self.thread_ts.as_deref().is_some_and(|t| t != self.ts)
    }

    /// The first message of a thread that has replies.
    pub fn is_parent(&self) -> bool {
        self.thread_ts.as_deref() == Some(self.ts.as_str()) && self.reply_count.unwrap_or(0) > 0
    }

    /// The ID of who wrote it: a user, else a bot.
    pub fn author(&self) -> String {
        self.user.clone().or_else(|| self.bot_id.clone()).unwrap_or_default()
    }

    /// User IDs mentioned as `<@U…>` in the text.
    pub fn mentions(&self) -> Vec<String> {
        let mut out = Vec::new();
        for token in tokens(&self.text) {
            if let Some(rest) = token.strip_prefix('@') {
                let id = rest.split('|').next().unwrap_or_default();
                if !id.is_empty() && !out.iter().any(|o| o == id) {
                    out.push(id.to_string());
                }
            }
        }
        out
    }
}

/// Slack timestamps (`"1712345678.000200"`) in milliseconds.
pub fn ts_millis(ts: &str) -> Option<i64> {
    let (secs, frac) = ts.split_once('.').unwrap_or((ts, ""));
    let secs: i64 = secs.parse().ok()?;
    let mut ms = 0i64;
    for (i, c) in frac.chars().take(3).enumerate() {
        let d = i64::from(c.to_digit(10)?);
        ms += d * 10i64.pow(2 - i as u32);
    }
    Some(secs * 1000 + ms)
}

/// Compares two Slack timestamps numerically.
pub fn ts_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |t: &str| {
        let (s, f) = t.split_once('.').unwrap_or((t, "0"));
        (s.parse::<u64>().unwrap_or(0), format!("{f:0<6}").chars().take(6).collect::<String>().parse::<u64>().unwrap_or(0))
    };
    parse(a).cmp(&parse(b))
}

pub fn external_id(channel: &str, ts: &str) -> String {
    format!("{channel}:{ts}")
}

/// Splits a message external ID back into channel and timestamp.
pub fn split_external_id(id: &str) -> Option<(&str, &str)> {
    id.split_once(':').filter(|(c, t)| !c.is_empty() && !t.is_empty())
}

/// The `<…>` tokens in a Slack message text, without the brackets.
fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split('<').skip(1).filter_map(|part| part.split_once('>').map(|(t, _)| t))
}

/// Slack's emoji names that differ from the shortcodes `text::emojify` knows.
const SLACK_EMOJI: &[(&str, &str)] = &[
    ("+1", "👍"),
    ("-1", "👎"),
    ("heart", "❤️"),
    ("joy", "😂"),
    ("tada", "🎉"),
    ("eyes", "👀"),
    ("fire", "🔥"),
    ("pray", "🙏"),
    ("clap", "👏"),
    ("white_check_mark", "✅"),
    ("heavy_check_mark", "✔️"),
    ("100", "💯"),
    ("rocket", "🚀"),
    ("thinking_face", "🤔"),
    ("slightly_smiling_face", "🙂"),
    ("smile", "😄"),
    ("sob", "😭"),
    ("raised_hands", "🙌"),
    ("ok_hand", "👌"),
    ("wave", "👋"),
    ("muscle", "💪"),
    ("sparkles", "✨"),
    ("x", "❌"),
    ("warning", "⚠️"),
    ("laughing", "😆"),
    ("grinning", "😀"),
    ("sweat_smile", "😅"),
    ("rolling_on_the_floor_laughing", "🤣"),
    ("hugging_face", "🤗"),
    ("party_popper", "🎉"),
    ("saluting_face", "🫡"),
    ("heart_eyes", "😍"),
    ("cry", "😢"),
    ("skull", "💀"),
    ("open_mouth", "😮"),
    ("hushed", "😯"),
    ("astonished", "😲"),
    ("exploding_head", "🤯"),
    ("confused", "😕"),
    ("slightly_frowning_face", "🙁"),
    ("disappointed", "😞"),
    ("grimacing", "😬"),
    ("upside_down_face", "🙃"),
    ("face_palm", "🤦"),
    ("see_no_evil", "🙈"),
    ("smiling_face_with_3_hearts", "🥰"),
    ("star-struck", "🤩"),
    ("broken_heart", "💔"),
    ("raised_hand", "✋"),
    ("point_up_2", "👆"),
    ("heavy_plus_sign", "➕"),
    ("ballot_box_with_check", "☑️"),
    ("bulb", "💡"),
    ("memo", "📝"),
    ("dart", "🎯"),
    ("trophy", "🏆"),
    ("boom", "💥"),
    ("zap", "⚡"),
    ("coffee", "☕"),
    ("pushpin", "📌"),
];

/// A Slack reaction name as an emoji, or `:name:` when it is a custom one.
pub fn reaction_emoji(name: &str) -> String {
    let base = name.split("::").next().unwrap_or(name);
    if let Some((_, e)) = SLACK_EMOJI.iter().find(|(n, _)| *n == base) {
        return (*e).to_string();
    }
    text::emojify(&format!(":{base}:"))
}

/// An emoji (or `:name:`) as the name `reactions.add` wants.
pub fn reaction_name(emoji: &str) -> String {
    let e = emoji.trim();
    if let Some(name) = e.strip_prefix(':').and_then(|n| n.strip_suffix(':')) {
        return name.to_string();
    }
    let bare = |s: &str| s.trim_end_matches('\u{FE0F}').to_string();
    if let Some((n, _)) = SLACK_EMOJI.iter().find(|(_, x)| bare(x) == bare(e)) {
        return (*n).to_string();
    }
    e.to_string()
}

/// The reaction list the store keeps: one entry per person who reacted.
pub fn reactions(msg: &SlackMessage) -> Vec<String> {
    let mut out = Vec::new();
    for r in &msg.reactions {
        let count = r.count.unwrap_or(r.users.len() as i64).clamp(1, 20);
        let emoji = reaction_emoji(&r.name);
        for _ in 0..count {
            out.push(emoji.clone());
        }
    }
    out
}

/// Turns Slack `mrkdwn` into the plain text Birdsong shows: mentions become
/// names, links keep their label and URL, and entities are decoded.
pub fn render_text(raw: &str, names: &dyn Fn(&str) -> Option<String>, channels: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('<') {
        let (before, after) = rest.split_at(start);
        out.push_str(before);
        let after = after.get(1..).unwrap_or_default();
        let Some(end) = after.find('>') else {
            out.push('<');
            rest = after;
            continue;
        };
        let (token, tail) = after.split_at(end);
        out.push_str(&render_token(token, names, channels));
        rest = tail.get(1..).unwrap_or_default();
    }
    out.push_str(rest);
    let decoded = out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    text::emojify(&decoded)
}

fn render_token(token: &str, names: &dyn Fn(&str) -> Option<String>, channels: &dyn Fn(&str) -> Option<String>) -> String {
    let (target, label) = match token.split_once('|') {
        Some((t, l)) => (t, Some(l)),
        None => (token, None),
    };
    if let Some(id) = target.strip_prefix('@') {
        let name = names(id).or_else(|| label.map(str::to_string)).unwrap_or_else(|| id.to_string());
        return format!("@{name}");
    }
    if let Some(id) = target.strip_prefix('#') {
        let name = label.map(str::to_string).or_else(|| channels(id)).unwrap_or_else(|| id.to_string());
        return format!("#{name}");
    }
    if let Some(special) = target.strip_prefix('!') {
        if let Some(l) = label {
            return l.to_string();
        }
        let word = special.split('^').next().unwrap_or(special);
        return format!("@{word}");
    }
    let url = target.strip_prefix("mailto:").unwrap_or(target);
    match label {
        Some(l) if l != url && l != target => format!("{l} ({url})"),
        _ => url.to_string(),
    }
}

/// Collects the readable text of a Block Kit element tree: every `text`
/// string, from section, header, context and rich text blocks alike.
fn block_text(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            // Buttons and menus carry labels, not message text.
            if map.get("type").and_then(Value::as_str) == Some("actions") {
                return;
            }
            match map.get("text") {
                // Not trimmed here: rich text runs join into one line below.
                Some(Value::String(t)) if !t.trim().is_empty() => out.push(t.clone()),
                Some(nested @ Value::Object(_)) => block_text(nested, out),
                _ => {}
            }
            for key in ["fields", "elements"] {
                if let Some(Value::Array(items)) = map.get(key) {
                    let mut parts = Vec::new();
                    for item in items {
                        block_text(item, &mut parts);
                    }
                    // Rich text runs are pieces of one line; other lists are lines.
                    let inline = map.get("type").and_then(Value::as_str).is_some_and(|t| t.starts_with("rich_text_") && t != "rich_text_list");
                    if inline {
                        let line = parts.concat();
                        if !line.trim().is_empty() {
                            out.push(line.trim().to_string());
                        }
                    } else {
                        out.extend(parts);
                    }
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|i| block_text(i, out)),
        _ => {}
    }
}

/// Text to show for a message with no `text`: its blocks, else its legacy
/// attachments (`pretext`, `title`, `text`, else `fallback`).
pub fn fallback_text(msg: &SlackMessage) -> String {
    let mut lines = Vec::new();
    for b in &msg.blocks {
        block_text(b, &mut lines);
    }
    if lines.is_empty() {
        for a in &msg.attachments {
            let field = |k: &str| a.get(k).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
            let parts: Vec<String> = ["pretext", "title", "text"].iter().filter_map(|k| field(k)).collect();
            if parts.is_empty() {
                lines.extend(field("fallback"));
            } else {
                lines.extend(parts);
            }
        }
    }
    lines.iter().map(|l| l.trim()).collect::<Vec<_>>().join("\n")
}

/// Everything `to_incoming` needs besides the message.
pub struct MapContext<'a> {
    pub chan: &'a Chan,
    pub title: &'a str,
    /// The user's own Slack user ID.
    pub me: &'a str,
    pub names: &'a dyn Fn(&str) -> Option<String>,
    pub channels: &'a dyn Fn(&str) -> Option<String>,
    /// For a thread reply: the parent's sender name and text, for a quote line.
    pub parent: Option<(&'a str, &'a str)>,
    pub read: bool,
}

/// The display name of a message's author.
pub fn sender_name(msg: &SlackMessage, cx: &MapContext) -> String {
    if let Some(u) = &msg.user
        && let Some(n) = (cx.names)(u)
    {
        return n;
    }
    msg.bot_profile
        .as_ref()
        .and_then(|b| b.name.clone())
        .or_else(|| msg.username.clone())
        .or_else(|| msg.user.clone())
        .or_else(|| msg.bot_id.clone())
        .unwrap_or_else(|| "Unknown".into())
}

/// Maps one Slack message to Birdsong's `IncomingMessage`, or `None` for a
/// message that shows nothing (a join notice, an empty message).
pub fn to_incoming(msg: &SlackMessage, cx: &MapContext) -> Option<IncomingMessage> {
    if !msg.shown() {
        return None;
    }
    let raw = if msg.text.trim().is_empty() { fallback_text(msg) } else { msg.text.clone() };
    let mut body = render_text(&raw, cx.names, cx.channels);
    if msg.subtype.as_deref() == Some("me_message") {
        body = format!("_{body}_");
    }
    let attachments: Vec<Attachment> = msg
        .files
        .iter()
        .filter(|f| f.mode.as_deref() != Some("tombstone"))
        .map(|f| Attachment {
            filename: f.name.clone().or_else(|| f.title.clone()).unwrap_or_else(|| f.id.clone()),
            mime_type: f.mimetype.clone().unwrap_or_else(|| "application/octet-stream".into()),
            size: f.size.unwrap_or(0),
            url: None,
            key: None,
            iv: None,
        })
        .collect();
    if body.trim().is_empty() && attachments.is_empty() {
        return None;
    }
    if msg.is_reply()
        && let Some((who, quoted)) = cx.parent
    {
        body = text::with_reply(&body, who, quoted);
    }
    let author = msg.author();
    let participants: Vec<String> = [author.clone(), cx.me.to_string()].into_iter().filter(|p| !p.is_empty()).collect();
    let outbound = !cx.me.is_empty() && msg.user.as_deref() == Some(cx.me);
    Some(IncomingMessage {
        external_id: external_id(&cx.chan.id, &msg.ts),
        thread_key: cx.chan.id.clone(),
        thread_title: cx.title.to_string(),
        participants,
        sender_name: sender_name(msg, cx),
        sender_handle: author,
        sent_at: ts_millis(&msg.ts).unwrap_or_else(birdsong_core::now_millis),
        subject: None,
        body,
        outbound,
        read: cx.read || outbound,
        attachments,
        html: None,
    })
}

/// Escapes text for `chat.postMessage`: Slack wants `&`, `<` and `>` encoded.
pub fn escape_outgoing(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The name to show for a user from a `users.info` `user` object.
pub fn user_display_name(user: &Value) -> Option<String> {
    let profile = user.get("profile");
    let pick = |v: Option<&Value>, k: &str| v.and_then(|p| p.get(k)).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string);
    pick(profile, "display_name")
        .or_else(|| pick(profile, "real_name"))
        .or_else(|| pick(Some(user), "real_name"))
        .or_else(|| pick(Some(user), "name"))
}
