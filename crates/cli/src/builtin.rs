//! Chats from Birdsong's built-in connectors (Telegram, Slack, Teams, Google
//! Chat, Matrix) and its sample accounts. The app runs those connectors and stores their conversations in the
//! shared SQLite store under each account's id; the CLI only reads them there
//! and queues drafts into the outbox, which the app sends on approval.
//!
//! Chat ids for these chats are `<platform>:<conversation id>`, for example
//! `telegram:3f2a…`. The prefix keeps them apart from Beeper ids (`!room:server`)
//! and iMessage ids (`iMessage;-;…`).

use std::collections::HashMap;

use birdsong_core::config::ConfigKind;
use birdsong_core::{AccountConfig, Configuration, paths};

/// Every built-in chat platform: config kind, id prefix and display name.
const PLATFORMS: [(ConfigKind, &str, &str); 7] = [
    (ConfigKind::Telegram, "telegram", "Telegram"),
    (ConfigKind::Slack, "slack", "Slack"),
    (ConfigKind::Teams, "teams", "Teams"),
    (ConfigKind::Googlechat, "googlechat", "Google Chat"),
    (ConfigKind::Whatsapp, "whatsapp", "WhatsApp"),
    (ConfigKind::Matrix, "matrix", "Matrix"),
    (ConfigKind::Demo, "demo", "Demo"),
];

pub fn is_builtin(kind: ConfigKind) -> bool {
    PLATFORMS.iter().any(|p| p.0 == kind)
}

/// The id prefix for a platform, e.g. `telegram`.
pub fn key(kind: ConfigKind) -> Option<&'static str> {
    PLATFORMS.iter().find(|p| p.0 == kind).map(|p| p.1)
}

/// The display name for a platform, e.g. `Google Chat`.
pub fn name(kind: ConfigKind) -> Option<&'static str> {
    PLATFORMS.iter().find(|p| p.0 == kind).map(|p| p.2)
}

/// The platform a user typed as a source or network: `telegram`, `Google Chat`, `gchat`…
pub fn platform_of(word: &str) -> Option<ConfigKind> {
    let w: String = word.chars().filter(|c| !c.is_whitespace() && *c != '-' && *c != '_').collect::<String>().to_lowercase();
    match w.as_str() {
        "gchat" | "hangouts" => Some(ConfigKind::Googlechat),
        "msteams" | "microsoftteams" => Some(ConfigKind::Teams),
        _ => PLATFORMS.iter().find(|p| p.1 == w).map(|p| p.0),
    }
}

pub fn chat_id(kind: ConfigKind, conversation_id: &str) -> String {
    format!("{}:{conversation_id}", key(kind).unwrap_or("chat"))
}

/// Splits `telegram:<conversation id>` into its platform and store conversation id.
pub fn parse_chat_id(id: &str) -> Option<(ConfigKind, &str)> {
    let (prefix, rest) = id.trim().split_once(':')?;
    let kind = PLATFORMS.iter().find(|p| p.1.eq_ignore_ascii_case(prefix))?.0;
    let ok = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then_some((kind, rest))
}

pub fn is_builtin_chat(id: &str) -> bool {
    parse_chat_id(id).is_some()
}

/// One configured built-in chat account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatAccount {
    pub id: String,
    pub kind: ConfigKind,
    pub label: String,
    /// The network shown in output: the platform name, plus the account label
    /// when more than one account uses that platform.
    pub network: String,
}

/// The built-in chat accounts in `cfg`, keyed by account id.
pub fn accounts_in(cfg: &Configuration) -> HashMap<String, ChatAccount> {
    let builtin: Vec<&AccountConfig> = cfg.accounts.iter().filter(|a| is_builtin(a.kind)).collect();
    builtin
        .iter()
        .map(|a| {
            let platform = name(a.kind).unwrap_or("Chat");
            let shared = builtin.iter().filter(|b| b.kind == a.kind).count() > 1;
            let network = if shared && !a.label.is_empty() && a.label != platform { format!("{platform} · {}", a.label) } else { platform.to_string() };
            (a.id.clone(), ChatAccount { id: a.id.clone(), kind: a.kind, label: a.label.clone(), network })
        })
        .collect()
}

/// The built-in chat accounts in Birdsong's config file. A missing or unreadable
/// config means none; this never creates the file.
pub fn accounts() -> HashMap<String, ChatAccount> {
    let path = paths::config();
    if !path.exists() {
        return HashMap::new();
    }
    Configuration::load(&path).map(|c| accounts_in(&c)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(id: &str, kind: &str, label: &str) -> serde_json::Value {
        serde_json::json!({"id": id, "kind": kind, "label": label, "address": id})
    }

    #[test]
    fn ids_round_trip() {
        let id = chat_id(ConfigKind::Googlechat, "0123abcd");
        assert_eq!(id, "googlechat:0123abcd");
        assert_eq!(parse_chat_id(&id), Some((ConfigKind::Googlechat, "0123abcd")));
        assert_eq!(parse_chat_id("Telegram:ff00"), Some((ConfigKind::Telegram, "ff00")));
        assert!(is_builtin_chat("slack:abc"));
    }

    #[test]
    fn other_ids_are_not_builtin() {
        for id in ["!room1:beeper.com", "iMessage;-;+15550100", "iMessage;+;chat123", "slack:", "slack:a b", "discord:abc", "Book Club", "telegram"] {
            assert!(!is_builtin_chat(id), "{id}");
        }
    }

    #[test]
    fn platform_words() {
        assert_eq!(platform_of("telegram"), Some(ConfigKind::Telegram));
        assert_eq!(platform_of("Google Chat"), Some(ConfigKind::Googlechat));
        assert_eq!(platform_of("gchat"), Some(ConfigKind::Googlechat));
        assert_eq!(platform_of("MS Teams"), Some(ConfigKind::Teams));
        assert_eq!(platform_of("whatsapp"), Some(ConfigKind::Whatsapp));
        assert_eq!(platform_of("discord"), None);
        assert_eq!(name(ConfigKind::Googlechat), Some("Google Chat"));
        assert_eq!(name(ConfigKind::Beeper), None);
    }

    #[test]
    fn accounts_from_config() {
        let cfg: Configuration = serde_json::from_value(serde_json::json!({"accounts": [
            acct("tg", "telegram", "Telegram"),
            acct("s1", "slack", "Acme"),
            acct("s2", "slack", "Home"),
            acct("bp", "beeper", "Beeper"),
            {"id": "work", "kind": "imap", "label": "Work", "address": "me@work.example"},
        ]}))
        .unwrap_or_default();
        let a = accounts_in(&cfg);
        assert_eq!(a.len(), 3);
        assert_eq!(a.get("tg").map(|x| x.network.as_str()), Some("Telegram"));
        assert_eq!(a.get("s1").map(|x| x.network.as_str()), Some("Slack · Acme"));
        assert_eq!(a.get("s2").map(|x| (x.kind, x.label.as_str())), Some((ConfigKind::Slack, "Home")));
        assert!(!a.contains_key("bp"));
    }
}
