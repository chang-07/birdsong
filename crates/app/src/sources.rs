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
            if let Some(n) = NETWORKS.iter().find(|n| p.starts_with(n.0)) {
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

    pub fn network_color(name: &str) -> &'static str {
        if name == "Mail" {
            return "#9B9A97";
        }
        NETWORKS.iter().find(|n| n.1 == name).map_or("#9B9A97", |n| n.2)
    }

    pub fn blocked_network(&self) -> bool {
        self.name.eq_ignore_ascii_case("discord")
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
