//! Plain records and enums that cross the FFI. They copy data out of
//! `birdsong-core`'s model so the Swift API stays stable when core changes.

use birdsong_core::{AccountKind, Message, Receipt, SearchHit, store::StoreError};
use serde::{Deserialize, Serialize};

/// Every error the phone API returns. Swift sees it as `MobileError`, thrown.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MobileError {
    /// The database failed (I/O, corruption, a locked file).
    #[error("store: {message}")]
    Store { message: String },
    /// No conversation, message or draft has this id.
    #[error("not found: {id}")]
    NotFound { id: String },
    /// The call is not valid (an empty body, a bad cursor, a draft that is no longer pending).
    #[error("invalid: {message}")]
    Invalid { message: String },
    /// The call needs a paired Mac, and this iPhone has none.
    #[error("not paired")]
    NotPaired,
    /// The feature is not in this build (for example peer-to-peer sync).
    #[error("unavailable: {message}")]
    Unavailable { message: String },
    /// Pairing or sync failed (the Mac did not answer, the relay refused, a bad code).
    #[error("sync: {message}")]
    Sync { message: String },
    /// The Keychain callback failed.
    #[error("keychain: {message}")]
    Keychain { message: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for MobileError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Keychain { message: e.reason }
    }
}

impl From<birdsong_sync::SyncError> for MobileError {
    fn from(e: birdsong_sync::SyncError) -> Self {
        Self::Sync { message: e.to_string() }
    }
}

impl From<StoreError> for MobileError {
    fn from(e: StoreError) -> Self {
        Self::Store { message: e.to_string() }
    }
}

impl From<rusqlite::Error> for MobileError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Store { message: e.to_string() }
    }
}

impl From<serde_json::Error> for MobileError {
    fn from(e: serde_json::Error) -> Self {
        Self::Store { message: e.to_string() }
    }
}

impl From<std::io::Error> for MobileError {
    fn from(e: std::io::Error) -> Self {
        Self::Store { message: e.to_string() }
    }
}

pub type MobileResult<T> = Result<T, MobileError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ConversationKind {
    Email,
    Chat,
}

impl From<AccountKind> for ConversationKind {
    fn from(k: AccountKind) -> Self {
        match k {
            AccountKind::Email => Self::Email,
            AccountKind::Matrix => Self::Chat,
        }
    }
}

/// Which conversations a list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ConversationFilter {
    /// Every conversation that is not archived.
    Inbox,
    /// Not archived, with at least one unread message.
    Unread,
    Archived,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Account {
    pub id: String,
    pub kind: ConversationKind,
    pub label: String,
    pub self_handle: String,
    pub color_hex: String,
}

/// One row of a conversation list.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ConversationSummary {
    pub id: String,
    pub account_id: String,
    pub account_label: String,
    pub account_color_hex: String,
    pub kind: ConversationKind,
    pub title: String,
    pub participants: Vec<String>,
    /// Milliseconds since 1970.
    pub last_activity: i64,
    pub unread_count: i64,
    pub archived: bool,
    pub muted: bool,
    /// The newest message's text on one line, cut to about 300 characters.
    pub preview: String,
    pub preview_sender: String,
    pub preview_outbound: bool,
}

/// One page of a conversation list. Pass `next_cursor` back to get the next
/// page; it is `None` on the last page.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ConversationPage {
    pub items: Vec<ConversationSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AttachmentInfo {
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DeliveryState {
    None,
    Delivered { at: i64 },
    Read { at: i64 },
}

impl From<Receipt> for DeliveryState {
    fn from(r: Receipt) -> Self {
        match r {
            Receipt::None => Self::None,
            Receipt::Delivered(at) => Self::Delivered { at },
            Receipt::Read(at) => Self::Read { at },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MessageItem {
    pub id: String,
    pub conversation_id: String,
    pub account_id: String,
    pub sender_name: String,
    pub sender_handle: String,
    /// Milliseconds since 1970.
    pub sent_at: i64,
    pub subject: Option<String>,
    /// Plain text. Email HTML, when there is some, comes from `message_html`.
    pub body: String,
    pub outbound: bool,
    pub read: bool,
    pub attachments: Vec<AttachmentInfo>,
    pub reactions: Vec<String>,
    pub delivery: DeliveryState,
}

impl From<Message> for MessageItem {
    fn from(m: Message) -> Self {
        Self {
            id: m.id,
            conversation_id: m.conversation_id,
            account_id: m.account_id,
            sender_name: m.sender_name,
            sender_handle: m.sender_handle,
            sent_at: m.sent_at,
            subject: m.subject,
            body: m.body,
            outbound: m.outbound,
            read: m.read,
            attachments: m
                .attachments
                .into_iter()
                .map(|a| AttachmentInfo { filename: a.filename, mime_type: a.mime_type, size: a.size })
                .collect(),
            reactions: m.reactions,
            delivery: m.receipt.into(),
        }
    }
}

/// Messages of one conversation, oldest first. `has_older` says whether a
/// call to `messages` with `before` set to the first id here returns more.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MessagePage {
    pub messages: Vec<MessageItem>,
    pub has_older: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SearchResult {
    pub message: MessageItem,
    pub conversation_title: String,
    pub conversation_kind: ConversationKind,
    pub account_label: String,
    pub account_color_hex: String,
}

impl From<SearchHit> for SearchResult {
    fn from(h: SearchHit) -> Self {
        Self {
            message: h.message.into(),
            conversation_title: h.conversation_title,
            conversation_kind: h.conversation_kind.into(),
            account_label: h.account_label,
            account_color_hex: h.account_color_hex,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct InboxCounts {
    pub total: i64,
    pub unread: i64,
    pub mail_total: i64,
    pub mail_unread: i64,
    pub drafts_pending: i64,
}

/// A draft (from the assistant, the MCP server or auto-draft) that waits for a
/// person to approve or discard it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DraftItem {
    pub id: String,
    pub account_id: String,
    pub conversation_id: String,
    pub conversation_title: String,
    pub network: Option<String>,
    pub body: String,
    pub created_by: String,
    pub created_at: i64,
    /// Email only; empty for chats.
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: Option<String>,
}

/// A change the phone asks the Mac to make. The phone queues it in its local
/// command table; the sync layer delivers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutboxCommand {
    /// Send a new message in an existing conversation.
    SendMessage { conversation_id: String, body: String },
    /// Approve a pending draft. `body` replaces the draft's text when set.
    ApproveDraft { draft_id: String, body: Option<String> },
    DiscardDraft { draft_id: String },
    MarkRead { conversation_id: String, read: bool },
    Archive { conversation_id: String, archived: bool },
    Mute { conversation_id: String, muted: bool },
}

impl OutboxCommand {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SendMessage { .. } => "send_message",
            Self::ApproveDraft { .. } => "approve_draft",
            Self::DiscardDraft { .. } => "discard_draft",
            Self::MarkRead { .. } => "mark_read",
            Self::Archive { .. } => "archive",
            Self::Mute { .. } => "mute",
        }
    }

    /// The conversation or draft the command acts on.
    pub fn target(&self) -> &str {
        match self {
            Self::SendMessage { conversation_id, .. }
            | Self::MarkRead { conversation_id, .. }
            | Self::Archive { conversation_id, .. }
            | Self::Mute { conversation_id, .. } => conversation_id,
            Self::ApproveDraft { draft_id, .. } | Self::DiscardDraft { draft_id } => draft_id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CommandStatus {
    /// Waiting for the sync layer.
    Queued,
    /// The Mac has the command.
    Delivered,
    /// The Mac refused it, or it could not be delivered. `error` says why.
    Failed,
}

impl CommandStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
        }
    }

    pub(crate) fn parse(s: &str) -> Self {
        match s {
            "delivered" => Self::Delivered,
            "failed" => Self::Failed,
            _ => Self::Queued,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct QueuedCommand {
    pub id: String,
    /// Queue order; the sync layer delivers in this order.
    pub seq: i64,
    pub command: OutboxCommand,
    pub status: CommandStatus,
    pub created_at: i64,
    pub error: Option<String>,
}

/// What changed in the replica, so the UI reloads only what it shows.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum StoreChange {
    /// These conversations changed (title, unread, archived, muted, newest
    /// message). Conversation lists that show them should reload.
    Conversations { ids: Vec<String> },
    /// Messages of this conversation changed.
    Messages { conversation_id: String },
    /// The set of drafts awaiting approval changed.
    Drafts,
    /// The local command queue changed.
    Commands,
    /// Too much changed to list (first sync, a reset). Reload everything.
    All,
}
