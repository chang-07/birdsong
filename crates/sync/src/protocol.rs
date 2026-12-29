//! The messages inside data frames. They are JSON objects tagged by `"type"`.
//! Unknown message types decode as [`SyncMessage::Unknown`] and are ignored, and
//! unknown fields are ignored, so a newer peer can add both without breaking an
//! older one. Anything that changes meaning bumps [`PROTOCOL_VERSION`].

use serde::{Deserialize, Serialize};

/// The protocol version this build speaks.
pub const PROTOCOL_VERSION: u16 = 1;
/// The oldest version this build still accepts.
pub const MIN_PROTOCOL_VERSION: u16 = 1;

pub type Millis = i64;

/// Where a replica stands in the hub's change log. Only meaningful within one
/// `epoch`; the hub answers a cursor of another epoch with a full snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Cursor {
    pub epoch: String,
    pub seq: i64,
}

/// What the phone wants to keep. The hub filters snapshots and changes with it and
/// the phone trims its replica with it ([`crate::replica::ReplicaStore::compact`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplicaPolicy {
    /// Messages older than this many days are left out.
    pub max_age_days: u32,
    /// At most this many of the newest messages per conversation.
    pub max_messages_per_conversation: u32,
    /// At most this many of the most recently active conversations in a snapshot.
    pub max_conversations: u32,
    /// Message bodies are cut to this many bytes (on a char boundary).
    pub max_body_bytes: u32,
    /// Send drafts and outbox items.
    pub include_drafts: bool,
}

impl Default for ReplicaPolicy {
    fn default() -> Self {
        Self {
            max_age_days: 30,
            max_messages_per_conversation: 200,
            max_conversations: 500,
            max_body_bytes: 16 * 1024,
            include_drafts: true,
        }
    }
}

impl ReplicaPolicy {
    /// The oldest `sent_at` kept at time `now`.
    pub fn cutoff(&self, now: Millis) -> Millis {
        now.saturating_sub(i64::from(self.max_age_days).saturating_mul(86_400_000))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Account,
    Conversation,
    Message,
    Draft,
    Event,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub id: String,
    /// "email" or "matrix" (the store's kinds); new kinds may appear.
    pub kind: String,
    pub label: String,
    pub color_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationRecord {
    pub id: String,
    pub account_id: String,
    pub kind: String,
    pub title: String,
    pub participants: Vec<String>,
    pub last_activity: Millis,
    pub unread_count: i64,
    pub archived: bool,
    pub muted: bool,
}

/// Attachment metadata only. Content is not synced in protocol 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRecord {
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptState {
    #[default]
    None,
    Delivered,
    Read,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub id: String,
    pub conversation_id: String,
    pub account_id: String,
    pub sender_name: String,
    pub sender_handle: String,
    pub sent_at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub body: String,
    /// The body was cut to the policy's `max_body_bytes`.
    #[serde(default)]
    pub truncated: bool,
    pub outbound: bool,
    pub read: bool,
    #[serde(default)]
    pub attachments: Vec<AttachmentRecord>,
    #[serde(default)]
    pub reactions: Vec<String>,
    #[serde(default)]
    pub receipt: ReceiptState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecord {
    pub id: String,
    pub account_id: String,
    pub conversation_id: String,
    pub conversation_title: String,
    #[serde(default)]
    pub network: Option<String>,
    pub body: String,
    /// "pending", "approved", "sent", "rejected" or "failed".
    pub status: String,
    pub created_by: String,
    pub created_at: Millis,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub to: Vec<String>,
    #[serde(default)]
    pub subject: Option<String>,
}

/// Reserved for calendar events. Protocol 1 hubs do not send them yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRecord {
    pub id: String,
    pub title: String,
    pub starts_at: Millis,
    pub ends_at: Millis,
    #[serde(default)]
    pub location: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "entity", rename_all = "snake_case")]
pub enum Entity {
    Account(AccountRecord),
    Conversation(ConversationRecord),
    Message(MessageRecord),
    Draft(DraftRecord),
    Event(EventRecord),
}

impl Entity {
    pub fn kind(&self) -> EntityKind {
        match self {
            Self::Account(_) => EntityKind::Account,
            Self::Conversation(_) => EntityKind::Conversation,
            Self::Message(_) => EntityKind::Message,
            Self::Draft(_) => EntityKind::Draft,
            Self::Event(_) => EntityKind::Event,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Account(a) => &a.id,
            Self::Conversation(c) => &c.id,
            Self::Message(m) => &m.id,
            Self::Draft(d) => &d.id,
            Self::Event(e) => &e.id,
        }
    }
}

/// One change. `seq` is the hub's change-log position of this state; a replica
/// applies a record only if `seq` is not older than what it holds for that entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // records live in short-lived Vecs; boxing buys nothing
pub enum Record {
    Upsert { seq: i64, entity: Entity },
    Delete { seq: i64, kind: EntityKind, id: String },
}

impl Record {
    pub fn seq(&self) -> i64 {
        match self {
            Self::Upsert { seq, .. } | Self::Delete { seq, .. } => *seq,
        }
    }

    pub fn key(&self) -> (EntityKind, &str) {
        match self {
            Self::Upsert { entity, .. } => (entity.kind(), entity.id()),
            Self::Delete { kind, id, .. } => (*kind, id),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BatchKind {
    /// Part `part` of snapshot `snapshot`. The replica replaces its whole content
    /// with the snapshot: on `last` it drops every entity the snapshot did not name.
    /// Parts arrive in order; a gap means the snapshot must start again.
    Snapshot { snapshot: u64, part: u32, last: bool },
    /// Changes after `from`. A replica whose cursor is not `from` ignores the batch
    /// and sends a new `Hello`.
    Changes { from: Cursor },
}

/// A command a phone asks the hub to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Send a new message in a conversation. The person typed it on the phone, so the
    /// hub sends it without the draft approval step.
    SendMessage { conversation_id: String, body: String },
    /// Approve a pending draft (optionally with an edited body) and send it.
    ApproveDraft {
        draft_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edited_body: Option<String>,
    },
    DiscardDraft { draft_id: String },
    MarkRead { conversation_id: String, read: bool },
    Archive { conversation_id: String, archived: bool },
    Mute { conversation_id: String, muted: bool },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CommandOutcome {
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Failed { code: CommandError, message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandError {
    NotFound,
    InvalidState,
    Unsupported,
    SendFailed,
    Internal,
    /// The Mac stopped while running this send. It may or may not have gone out;
    /// the phone should tell the person to check the chat instead of retrying.
    OutcomeUnknown,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    UnsupportedVersion,
    BadRequest,
    Internal,
    #[serde(other)]
    Other,
}

/// Everything that travels inside a data frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncMessage {
    /// Phone → hub, on every (re)connect: "here is what I have, resume from there".
    /// `session` is a fresh random number per Hello; the hub stamps it on every batch
    /// it sends in reply, so the phone can ignore batches meant for an older Hello.
    Hello {
        proto: u16,
        min_proto: u16,
        #[serde(default)]
        session: u64,
        #[serde(default)]
        cursor: Option<Cursor>,
        #[serde(default)]
        policy: ReplicaPolicy,
    },
    /// Hub → phone: records and the cursor the replica reaches after applying them.
    Batch {
        id: u64,
        #[serde(default)]
        session: u64,
        kind: BatchKind,
        records: Vec<Record>,
        cursor: Cursor,
    },
    /// Phone → hub: batch `id` is applied. Opens the hub's send window.
    Ack { id: u64 },
    /// Phone → hub. `id` is chosen by the phone and makes retries idempotent.
    Command { id: String, issued_at: Millis, command: Command },
    /// Hub → phone. Sent again for a repeated command id.
    CommandResult { id: String, outcome: CommandOutcome },
    /// Hub → phone: this device was unpaired. The phone should wipe its replica.
    Revoked,
    /// Phone → hub: the person unpaired this phone on the phone. The hub forgets it,
    /// as if it was removed on the Mac.
    Goodbye,
    Ping { nonce: u64 },
    Pong { nonce: u64 },
    Error { code: ErrorCode, message: String },
    #[serde(other)]
    Unknown,
}

impl SyncMessage {
    pub fn to_bytes(&self) -> Result<Vec<u8>, crate::SyncError> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, crate::SyncError> {
        Ok(serde_json::from_slice(b)?)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn unknown_types_and_fields_are_tolerated() {
        let m = SyncMessage::from_bytes(br#"{"type":"future_thing","x":1}"#).unwrap();
        assert_eq!(m, SyncMessage::Unknown);
        let m = SyncMessage::from_bytes(br#"{"type":"ack","id":3,"extra":true}"#).unwrap();
        assert_eq!(m, SyncMessage::Ack { id: 3 });
        let c: Command = serde_json::from_str(r#"{"cmd":"pin","conversation_id":"x"}"#).unwrap();
        assert_eq!(c, Command::Unknown);
    }

    #[test]
    fn wire_shape_is_stable() {
        let m = SyncMessage::Command {
            id: "c1".into(),
            issued_at: 5,
            command: Command::MarkRead { conversation_id: "k".into(), read: true },
        };
        assert_eq!(
            String::from_utf8(m.to_bytes().unwrap()).unwrap(),
            r#"{"type":"command","id":"c1","issued_at":5,"command":{"cmd":"mark_read","conversation_id":"k","read":true}}"#
        );
        let r = Record::Delete { seq: 9, kind: EntityKind::Message, id: "m".into() };
        assert_eq!(serde_json::to_string(&r).unwrap(), r#"{"op":"delete","seq":9,"kind":"message","id":"m"}"#);
        let a = Record::Upsert {
            seq: 1,
            entity: Entity::Account(AccountRecord {
                id: "a".into(),
                kind: "email".into(),
                label: "W".into(),
                color_hex: "#000".into(),
            }),
        };
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(
            json,
            r##"{"op":"upsert","seq":1,"entity":{"entity":"account","id":"a","kind":"email","label":"W","color_hex":"#000"}}"##
        );
        assert_eq!(serde_json::from_str::<Record>(&json).unwrap(), a);
    }
}
