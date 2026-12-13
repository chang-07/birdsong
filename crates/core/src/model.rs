use serde::{Deserialize, Serialize};

pub type Millis = i64;

pub fn now_millis() -> Millis {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AccountKind {
    #[default]
    Email,
    Matrix,
}

impl AccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Matrix => "matrix",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s == "matrix" { Self::Matrix } else { Self::Email }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub kind: AccountKind,
    pub label: String,
    pub self_handle: String,
    pub color_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Conversation {
    pub id: String,
    pub account_id: String,
    pub kind: AccountKind,
    pub external_id: String,
    pub title: String,
    pub participants: Vec<String>,
    pub last_activity: Millis,
    pub unread_count: i64,
    pub archived: bool,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iv: Option<String>,
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        self.mime_type.starts_with("image/")
    }

    pub fn is_encrypted(&self) -> bool {
        self.key.is_some() && self.iv.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Message {
    pub id: String,
    pub conversation_id: String,
    pub account_id: String,
    pub external_id: String,
    pub sender_name: String,
    pub sender_handle: String,
    pub sent_at: Millis,
    pub subject: Option<String>,
    pub body: String,
    pub outbound: bool,
    pub read: bool,
    pub attachments: Vec<Attachment>,
    /// Filled only on the newest message of a thread load; `Store::message_html` has the rest.
    pub html: Option<String>,
    pub reactions: Vec<String>,
    pub receipt: Receipt,
}

/// Part of a conversation: a run of its newest messages, oldest first, and how
/// many messages the conversation holds in all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadPage {
    pub conversation: Conversation,
    pub messages: Vec<Message>,
    pub total: usize,
}

impl ThreadPage {
    /// Whether the conversation has messages older than the ones loaded.
    pub fn has_older(&self) -> bool {
        self.total > self.messages.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Default)]
#[serde(rename_all = "lowercase", tag = "state", content = "at")]
pub enum Receipt {
    #[default]
    None,
    Delivered(Millis),
    Read(Millis),
}

impl Receipt {
    pub fn from_times(delivered: Millis, read: Millis) -> Self {
        if read > 0 {
            Self::Read(read)
        } else if delivered > 0 {
            Self::Delivered(delivered)
        } else {
            Self::None
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IncomingMessage {
    pub external_id: String,
    pub thread_key: String,
    pub thread_title: String,
    pub participants: Vec<String>,
    pub sender_name: String,
    pub sender_handle: String,
    pub sent_at: Millis,
    pub subject: Option<String>,
    pub body: String,
    pub outbound: bool,
    pub read: bool,
    pub attachments: Vec<Attachment>,
    pub html: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FeedItem {
    pub conversation: Conversation,
    pub account_label: String,
    pub account_color_hex: String,
    pub preview: String,
    pub preview_sender: String,
    pub last_outbound: bool,
    pub faces: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SearchHit {
    pub message: Message,
    pub conversation_title: String,
    pub account_label: String,
    pub account_color_hex: String,
    pub conversation_external_id: String,
    pub conversation_kind: AccountKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InboxCounts {
    pub total: i64,
    pub unread: i64,
    /// The part of `total` and `unread` that is mail; the rest is chats.
    pub mail_total: i64,
    pub mail_unread: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FeedFilter {
    #[default]
    All,
    Unread,
    Archived,
}

#[derive(Debug, Clone)]
pub struct FeedQuery {
    pub filter: FeedFilter,
    pub account_id: Option<String>,
    pub account_ids: Option<Vec<String>>,
    /// A conversation listed even when `filter` would leave it out, such as the
    /// open one in an unread view after it has been read.
    pub keep: Option<String>,
    pub limit: i64,
}

impl Default for FeedQuery {
    fn default() -> Self {
        Self { filter: FeedFilter::All, account_id: None, account_ids: None, keep: None, limit: 200 }
    }
}

#[derive(Debug, Clone)]
pub struct UnreadConversation {
    pub id: String,
    pub title: String,
    pub kind: AccountKind,
    pub unread: i64,
}
