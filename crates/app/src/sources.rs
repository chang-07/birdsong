use birdsong_core::{AccountKind, FeedItem};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceInfo {
    pub name: String,
    pub color: String,
    pub glyph: &'static str,
    pub title: String,
}

const NETWORKS: &[(&str, &str, &str, &str)] = &[
    ("discord", "Discord", "#5865F2", "D"),
    ("instagram", "Instagram", "#E1306C", "I"),
    ("whatsapp", "WhatsApp", "#25D366", "W"),
    ("facebook", "Messenger", "#0084FF", "M"),
    ("messenger", "Messenger", "#0084FF", "M"),
    ("linkedin", "LinkedIn", "#0A66C2", "in"),
    ("telegram", "Telegram", "#2AABEE", "T"),
    ("signal", "Signal", "#3A76F0", "S"),
    ("slack", "Slack", "#4A154B", "#"),
    ("twitter", "X", "#1D1D1F", "X"),
    ("google messages", "Google Messages", "#1A73E8", "G"),
    ("google voice", "Google Voice", "#0F9D58", "V"),
    ("bluesky", "Bluesky", "#0085FF", "b"),
    ("imessage", "iMessage", "#34C759", "i"),
    ("sms", "SMS", "#30B94D", "s"),
    ("beeper", "Beeper", "#7B61FF", "B"),
];

impl SourceInfo {
    pub fn of(title: &str, kind: AccountKind, account_label: &str, account_color: &str) -> Self {
        if kind == AccountKind::Email {
            return Self { name: account_label.into(), color: account_color.into(), glyph: "@", title: title.into() };
        }
        if let Some((prefix, rest)) = title.split_once(" · ") {
            let p = prefix.to_lowercase();
            if let Some(n) = NETWORKS.iter().find(|n| p.starts_with(n.0) || p == n.1.to_lowercase()) {
                return Self { name: n.1.into(), color: n.2.into(), glyph: n.3, title: rest.into() };
            }
        }
        Self { name: account_label.into(), color: account_color.into(), glyph: "•", title: title.into() }
    }

    pub fn of_item(item: &FeedItem) -> Self {
        Self::of(&item.conversation.title, item.conversation.kind, &item.account_label, &item.account_color_hex)
    }

    pub fn network(item: &FeedItem) -> String {
        if item.conversation.kind == AccountKind::Email { "Mail".into() } else { Self::of_item(item).name }
    }
}

pub fn initials(name: &str) -> String {
    let words: Vec<&str> =
        name.split(|c: char| c.is_whitespace() || c == '@' || c == '.').filter(|w| !w.is_empty()).collect();
    let mut out = String::new();
    for w in words.iter().take(2) {
        if let Some(ch) = w.chars().find(|c| c.is_alphanumeric()) {
            out.extend(ch.to_uppercase());
        }
    }
    if out.is_empty() { "?".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::{AccountKind, SourceInfo};

    #[test]
    fn bridge_chats_show_their_network() {
        for n in birdsong_bridge_client::NETWORKS {
            let info = SourceInfo::of(&format!("{} · Ann · work", n.name), AccountKind::Matrix, "Mine", "#000000");
            assert_eq!((info.name.as_str(), info.color.as_str(), info.title.as_str()), (n.name, n.color, "Ann · work"));
        }
        let other = SourceInfo::of("Xavier · Ann", AccountKind::Matrix, "Mine", "#000000");
        assert_eq!((other.name.as_str(), other.title.as_str()), ("Mine", "Xavier · Ann"));
    }
}
