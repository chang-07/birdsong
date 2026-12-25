//! Pure mapping between Telegram data and Birdsong's model. Nothing here talks
//! to the network, so all of it is unit-tested.
//!
//! Keys:
//! - A conversation's `thread_key` is the chat's Bot API dialog id: a user id
//!   (`123`), a small group (`-456`) or a channel / supergroup (`-100789`).
//! - A message's `external_id` must be unique per account. Telegram numbers
//!   messages per account in private chats and small groups, but per channel in
//!   channels and supergroups, so channel messages carry the chat:
//!   `"-100789:42"`, others are just `"42"`.

use birdsong_core::{Account, IncomingMessage, Millis};

/// What kind of chat a message lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatKind {
    User,
    Group,
    Channel,
}

/// The parts of a Telegram message Birdsong keeps, taken out of the grammers
/// types so the mapping can be tested without a network client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TgMessage {
    /// Bot API dialog id of the chat.
    pub chat_id: i64,
    pub chat_kind: ChatKind,
    pub chat_title: String,
    pub id: i32,
    /// Seconds since the Unix epoch.
    pub date: i64,
    pub text: String,
    /// A short label for media without text, such as "Photo".
    pub media: Option<String>,
    pub outgoing: bool,
    /// The sender's display name, if Telegram sent it.
    pub sender_name: Option<String>,
    /// Bot API id of the sender, if any.
    pub sender_id: Option<i64>,
    /// Signature on a channel post.
    pub post_author: Option<String>,
    /// True when the message is a service message (joined, pinned, ...).
    pub service: bool,
    /// Id of the message this one answers, in the same chat.
    pub reply_to: Option<i32>,
}

pub fn thread_key(chat_id: i64) -> String {
    chat_id.to_string()
}

pub fn parse_thread_key(key: &str) -> Option<i64> {
    key.trim().parse().ok()
}

/// Bot API dialog ids for channels start with -100.
pub fn kind_of(chat_id: i64) -> ChatKind {
    if chat_id > 0 {
        ChatKind::User
    } else if chat_id <= -1_000_000_000_000 {
        ChatKind::Channel
    } else {
        ChatKind::Group
    }
}

pub fn external_id(chat_id: i64, message_id: i32) -> String {
    if kind_of(chat_id) == ChatKind::Channel { format!("{chat_id}:{message_id}") } else { message_id.to_string() }
}

/// The Telegram message id inside an `external_id`.
pub fn message_id(external_id: &str) -> Option<i32> {
    external_id.rsplit(':').next()?.parse().ok()
}

/// The `external_id`s a deletion refers to. Deletions outside channels don't
/// name the chat, which is fine because those ids are unique per account.
pub fn deleted_ids(channel_chat_id: Option<i64>, ids: &[i32]) -> Vec<String> {
    match channel_chat_id {
        Some(chat) => ids.iter().map(|id| external_id(chat, *id)).collect(),
        None => ids.iter().map(i32::to_string).collect(),
    }
}

/// Bot API dialog id of a channel from its bare id, as read-inbox updates give it.
pub fn channel_chat_id(bare: i64) -> i64 {
    -1_000_000_000_000 - bare
}

pub fn chat_title(title: &str, self_chat: bool) -> String {
    if self_chat {
        return "Saved Messages".into();
    }
    let t = title.trim();
    if t.is_empty() { "Telegram".into() } else { t.to_string() }
}

/// The text shown for a message, or `None` to skip it (service messages and
/// empty messages).
pub fn body(m: &TgMessage) -> Option<String> {
    if m.service {
        return None;
    }
    let text = m.text.trim();
    let body = match (&m.media, text.is_empty()) {
        (Some(label), true) => format!("[{label}]"),
        (Some(label), false) => format!("[{label}] {text}"),
        (None, false) => text.to_string(),
        (None, true) => return None,
    };
    Some(body)
}

pub fn sender_name(m: &TgMessage) -> String {
    if m.outgoing {
        return "You".into();
    }
    let named = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    named(&m.sender_name)
        .or_else(|| named(&m.post_author))
        .unwrap_or_else(|| if m.chat_kind == ChatKind::User { m.chat_title.clone() } else { "Unknown".into() })
}

/// Map a message. `read_inbox_max_id` is the newest incoming message the user
/// has read in this chat; `None` means unknown (a live update), which counts
/// incoming messages as unread.
pub fn incoming(m: &TgMessage, account: &Account, read_inbox_max_id: Option<i32>) -> Option<IncomingMessage> {
    let body = body(m)?;
    let sender_name = sender_name(m);
    let sender_handle = if m.outgoing {
        account.self_handle.clone()
    } else {
        m.sender_id.or((m.chat_kind == ChatKind::User).then_some(m.chat_id)).map(|id| id.to_string()).unwrap_or_default()
    };
    let participants: Vec<String> =
        [sender_name.clone(), account.self_handle.clone()].into_iter().filter(|p| !p.is_empty() && p != "You").collect();
    Some(IncomingMessage {
        external_id: external_id(m.chat_id, m.id),
        thread_key: thread_key(m.chat_id),
        thread_title: m.chat_title.clone(),
        participants,
        sender_name,
        sender_handle,
        sent_at: seconds_to_millis(m.date),
        subject: None,
        body,
        outbound: m.outgoing,
        read: m.outgoing || read_inbox_max_id.is_some_and(|max| m.id <= max),
        attachments: Vec::new(),
        html: None,
    })
}

pub fn seconds_to_millis(seconds: i64) -> Millis {
    seconds.saturating_mul(1000)
}

/// Clean a phone number for Telegram: digits with a leading plus.
pub fn normalize_phone(raw: &str) -> Option<String> {
    let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 5 || digits.len() > 15 {
        return None;
    }
    let international = raw.trim_start().starts_with('+') || raw.trim_start().starts_with("00");
    let digits = if raw.trim_start().starts_with("00") { digits.trim_start_matches("00").to_string() } else { digits };
    Some(if international { format!("+{digits}") } else { digits })
}

/// The login code without spaces or dashes ("12 345" -> "12345").
pub fn clean_code(raw: &str) -> String {
    raw.chars().filter(char::is_ascii_digit).collect()
}

/// How a Telegram error should be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The session no longer works; the user must sign in again.
    SignedOut(String),
    /// Anything else, shown as is. The connector retries.
    Other(String),
}

/// Explain an RPC error by its code and name (for example 401
/// `AUTH_KEY_UNREGISTERED`). `value` is the number Telegram attached, such as
/// the seconds of a flood wait.
pub fn explain_rpc(code: i32, name: &str, value: Option<u32>) -> Problem {
    const SIGNED_OUT: [&str; 6] =
        ["AUTH_KEY_UNREGISTERED", "SESSION_REVOKED", "SESSION_EXPIRED", "USER_DEACTIVATED", "AUTH_KEY_DUPLICATED", "AUTH_KEY_INVALID"];
    if code == 401 || SIGNED_OUT.iter().any(|n| name.starts_with(n)) {
        let why = match name {
            n if n.starts_with("USER_DEACTIVATED") => "Telegram deactivated this account.",
            "AUTH_KEY_DUPLICATED" => "Telegram saw this session used from two places at once and closed it.",
            "SESSION_REVOKED" => "This session was ended from another Telegram app.",
            _ => "Telegram signed this session out.",
        };
        return Problem::SignedOut(format!("{why} Remove the account and add Telegram again to sign in again."));
    }
    let text = match name {
        "API_ID_INVALID" | "API_ID_PUBLISHED_FLOOD" => {
            "Telegram rejected the api_id and api_hash. Check them at my.telegram.org.".to_string()
        }
        "PHONE_NUMBER_INVALID" => "Telegram does not know that phone number. Use the international format, such as +44 7700 900123.".into(),
        "PHONE_NUMBER_BANNED" => "Telegram has banned this phone number.".into(),
        "PHONE_NUMBER_FLOOD" | "PHONE_PASSWORD_FLOOD" => "Too many attempts for this number. Try again later.".into(),
        "PHONE_CODE_EXPIRED" => "The code expired. Ask for a new code.".into(),
        "PHONE_CODE_INVALID" | "PHONE_CODE_EMPTY" => "That code is not correct.".into(),
        "PASSWORD_HASH_INVALID" => "That password is not correct.".into(),
        "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" => match value {
            Some(s) => format!("Telegram asks to wait {} before the next try.", wait_text(s)),
            None => "Telegram asks to wait before the next try.".into(),
        },
        "PEER_ID_INVALID" | "CHANNEL_PRIVATE" | "CHAT_WRITE_FORBIDDEN" | "USER_BANNED_IN_CHANNEL" => {
            "You can't send messages to this chat.".into()
        }
        "REACTION_INVALID" | "REACTION_EMPTY" => "This chat doesn't allow that reaction.".into(),
        _ => format!("Telegram error {code} {name}"),
    };
    Problem::Other(text)
}

/// Longest flood wait the connector sleeps through in one go. A longer one
/// is slept in steps of this size, with the status kept up meanwhile.
pub const MAX_FLOOD_SLEEP: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The seconds of a flood wait, from an RPC error's code, name and value.
pub fn flood_wait_secs(code: i32, name: &str, value: Option<u32>) -> Option<u32> {
    let flood = code == 420 || matches!(name, "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT");
    if !flood {
        return None;
    }
    // Telegram always sends the seconds; without them wait a little anyway.
    Some(value.unwrap_or(5))
}

/// How long to sleep for a flood wait: what Telegram asked, plus one second
/// so the next call lands after the wait, at most `MAX_FLOOD_SLEEP`.
pub fn flood_sleep(seconds: u32) -> std::time::Duration {
    std::time::Duration::from_secs(u64::from(seconds) + 1).min(MAX_FLOOD_SLEEP)
}

/// The status line shown while a flood wait runs.
pub fn flood_status(seconds: u32) -> String {
    format!("Telegram asked to wait {seconds} s. Birdsong will continue after that.")
}

fn wait_text(seconds: u32) -> String {
    match seconds {
        0..=89 => format!("{seconds} seconds"),
        90..=5399 => format!("{} minutes", seconds.div_ceil(60)),
        _ => format!("{} hours", seconds.div_ceil(3600)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]
    use ::core::prelude::v1::test;
    use birdsong_core::AccountKind;

    use super::*;

    fn account() -> Account {
        Account {
            id: "telegram-1".into(),
            kind: AccountKind::Matrix,
            label: "Telegram".into(),
            self_handle: "+15550100".into(),
            color_hex: "#2AABEE".into(),
        }
    }

    fn msg() -> TgMessage {
        TgMessage {
            chat_id: 777,
            chat_kind: ChatKind::User,
            chat_title: "Ada Lovelace".into(),
            id: 42,
            date: 1_700_000_000,
            text: "hello".into(),
            media: None,
            outgoing: false,
            sender_name: Some("Ada Lovelace".into()),
            sender_id: Some(777),
            post_author: None,
            service: false,
            reply_to: None,
        }
    }

    #[test]
    fn keys_by_chat_kind() {
        assert_eq!(kind_of(777), ChatKind::User);
        assert_eq!(kind_of(-456), ChatKind::Group);
        assert_eq!(kind_of(-1_001_234_567_890), ChatKind::Channel);
        assert_eq!(external_id(777, 42), "42");
        assert_eq!(external_id(-456, 42), "42");
        assert_eq!(external_id(-1_001_234_567_890, 42), "-1001234567890:42");
        assert_eq!(message_id("42"), Some(42));
        assert_eq!(message_id("-1001234567890:42"), Some(42));
        assert_eq!(message_id("x"), None);
        assert_eq!(thread_key(-1_001_234_567_890), "-1001234567890");
        assert_eq!(parse_thread_key("-1001234567890"), Some(-1_001_234_567_890));
        assert_eq!(parse_thread_key("abc"), None);
        assert_eq!(channel_chat_id(1_234_567_890), -1_001_234_567_890);
    }

    #[test]
    fn deletions_name_channel_messages_with_their_chat() {
        assert_eq!(deleted_ids(None, &[1, 2]), vec!["1", "2"]);
        assert_eq!(deleted_ids(Some(-1_000_000_000_005), &[3]), vec!["-1000000000005:3"]);
    }

    #[test]
    fn maps_an_incoming_private_message() {
        let m = incoming(&msg(), &account(), Some(10)).unwrap();
        assert_eq!(m.external_id, "42");
        assert_eq!(m.thread_key, "777");
        assert_eq!(m.thread_title, "Ada Lovelace");
        assert_eq!(m.sender_name, "Ada Lovelace");
        assert_eq!(m.sender_handle, "777");
        assert_eq!(m.sent_at, 1_700_000_000_000);
        assert_eq!(m.body, "hello");
        assert!(!m.outbound);
        assert!(!m.read, "id 42 is above the read mark 10");
        assert_eq!(m.participants, vec!["Ada Lovelace", "+15550100"]);
    }

    #[test]
    fn read_state_follows_the_read_mark() {
        assert!(incoming(&msg(), &account(), Some(42)).unwrap().read);
        assert!(!incoming(&msg(), &account(), None).unwrap().read);
        let out = TgMessage { outgoing: true, ..msg() };
        let m = incoming(&out, &account(), None).unwrap();
        assert!(m.read && m.outbound);
        assert_eq!(m.sender_name, "You");
        assert_eq!(m.sender_handle, "+15550100");
    }

    #[test]
    fn channel_posts_use_the_signature_or_unknown() {
        let post = TgMessage {
            chat_id: -1_000_000_000_009,
            chat_kind: ChatKind::Channel,
            chat_title: "News".into(),
            sender_name: None,
            sender_id: None,
            post_author: Some("Editor".into()),
            ..msg()
        };
        let m = incoming(&post, &account(), None).unwrap();
        assert_eq!(m.external_id, "-1000000000009:42");
        assert_eq!(m.sender_name, "Editor");
        assert_eq!(m.sender_handle, "");
        let anon = TgMessage { post_author: None, ..post };
        assert_eq!(incoming(&anon, &account(), None).unwrap().sender_name, "Unknown");
    }

    #[test]
    fn media_and_service_messages() {
        let photo = TgMessage { text: String::new(), media: Some("Photo".into()), ..msg() };
        assert_eq!(body(&photo).as_deref(), Some("[Photo]"));
        let captioned = TgMessage { text: "look".into(), media: Some("Photo".into()), ..msg() };
        assert_eq!(body(&captioned).as_deref(), Some("[Photo] look"));
        assert!(incoming(&TgMessage { service: true, ..msg() }, &account(), None).is_none());
        assert!(incoming(&TgMessage { text: "  ".into(), ..msg() }, &account(), None).is_none());
    }

    #[test]
    fn titles() {
        assert_eq!(chat_title("  Book club ", false), "Book club");
        assert_eq!(chat_title("", false), "Telegram");
        assert_eq!(chat_title("Me", true), "Saved Messages");
    }

    #[test]
    fn phone_numbers_and_codes() {
        assert_eq!(normalize_phone("+44 7700 900-123").as_deref(), Some("+447700900123"));
        assert_eq!(normalize_phone("0044 7700 900123").as_deref(), Some("+447700900123"));
        assert_eq!(normalize_phone("(415) 555-0132").as_deref(), Some("4155550132"));
        assert_eq!(normalize_phone("12"), None);
        assert_eq!(clean_code(" 12-345 "), "12345");
    }

    #[test]
    fn explains_errors() {
        assert!(matches!(explain_rpc(401, "AUTH_KEY_UNREGISTERED", None), Problem::SignedOut(_)));
        assert!(matches!(explain_rpc(406, "AUTH_KEY_DUPLICATED", None), Problem::SignedOut(_)));
        let Problem::SignedOut(why) = explain_rpc(401, "SESSION_REVOKED", None) else { panic!() };
        assert!(why.contains("sign in again"));
        assert_eq!(
            explain_rpc(420, "FLOOD_WAIT", Some(120)),
            Problem::Other("Telegram asks to wait 2 minutes before the next try.".into())
        );
        assert!(matches!(explain_rpc(400, "PHONE_CODE_INVALID", None), Problem::Other(t) if t.contains("not correct")));
        assert_eq!(explain_rpc(500, "WEIRD", None), Problem::Other("Telegram error 500 WEIRD".into()));
    }

    #[test]
    fn flood_waits_are_read_capped_and_shown() {
        assert_eq!(flood_wait_secs(420, "FLOOD_WAIT", Some(120)), Some(120));
        assert_eq!(flood_wait_secs(420, "FLOOD_PREMIUM_WAIT", Some(7)), Some(7));
        assert_eq!(flood_wait_secs(420, "SLOWMODE_WAIT", None), Some(5));
        assert_eq!(flood_wait_secs(400, "PHONE_CODE_INVALID", None), None);
        assert_eq!(flood_sleep(120), std::time::Duration::from_secs(121));
        assert_eq!(flood_sleep(86_400), MAX_FLOOD_SLEEP);
        assert_eq!(flood_status(300), "Telegram asked to wait 300 s. Birdsong will continue after that.");
    }
}
