//! The messages of `bridge/PROTOCOL.md`. Nothing here derives `Debug` on message text.

use std::fmt;

use serde::Deserialize;

use crate::step::nullable;

pub(crate) const VERSION: u64 = 1;

/// An error from the helper. `code` is one of the protocol's codes, plus `stopped` and
/// `timeout`; the text is for a person.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BridgeError {
    #[serde(default, deserialize_with = "nullable")]
    pub code: String,
    #[serde(default, deserialize_with = "nullable")]
    pub message: String,
}

impl BridgeError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }

    pub(crate) fn stopped() -> Self {
        Self::new("stopped", "The chat network helper stopped. Try again.")
    }

    /// The stored sign-in no longer works.
    pub fn signed_out(&self) -> bool {
        matches!(self.code.as_str(), "not_logged_in" | "login_expired")
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.message.is_empty() {
            return f.write_str(&self.message);
        }
        f.write_str(match self.code.as_str() {
            "not_logged_in" | "login_expired" => "You're signed out. Sign in again.",
            "not_found" => "The chat network can't find that chat or message.",
            "unsupported" => "This chat network doesn't support that.",
            "network" => "Couldn't reach the chat network.",
            "rejected" => "The chat network refused.",
            _ => "Something went wrong in the chat network helper.",
        })
    }
}

impl std::error::Error for BridgeError {}

#[derive(Deserialize)]
pub(crate) struct Hello {
    pub version: u64,
    #[serde(default, deserialize_with = "nullable")]
    pub logins: Vec<serde_json::Value>,
    #[serde(default)]
    pub capabilities: Capabilities,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(default)]
pub(crate) struct Capabilities {
    pub replies: bool,
    pub reactions: bool,
    pub files: bool,
    pub read_receipts: bool,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self { replies: true, reactions: true, files: true, read_receipts: true }
    }
}

#[derive(Deserialize)]
pub(crate) struct Sent {
    #[serde(default, deserialize_with = "nullable")]
    pub message: String,
    #[serde(default, deserialize_with = "nullable")]
    pub sent_at: i64,
}

/// An event and its place in the helper's durable queue, if it is in there.
pub(crate) struct Numbered {
    pub seq: Option<u64>,
    pub event: Event,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub(crate) enum Event {
    Message { chat: Chat, message: Box<Incoming> },
    Edit { message: String, text: String },
    Delete { message: String },
    Reactions {
        message: String,
        #[serde(default, deserialize_with = "nullable")]
        emoji: Vec<String>,
    },
    Receipt {
        message: String,
        #[serde(default, deserialize_with = "nullable")]
        delivered_at: i64,
        #[serde(default, deserialize_with = "nullable")]
        read_at: i64,
    },
    Read { message: String },
    Chat { chat: Chat },
    State {
        state: String,
        #[serde(default, deserialize_with = "nullable")]
        detail: String,
    },
    #[serde(skip)]
    Unreadable,
}

#[derive(Clone, Deserialize)]
pub(crate) struct Chat {
    pub id: String,
    #[serde(default, deserialize_with = "nullable")]
    pub title: String,
    #[serde(default, deserialize_with = "nullable")]
    pub kind: String,
    #[serde(default, deserialize_with = "nullable")]
    pub people: Vec<Person>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub muted: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub archived: bool,
}

#[derive(Clone, Default, Deserialize)]
pub(crate) struct Person {
    #[serde(default, deserialize_with = "nullable")]
    pub id: String,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub me: bool,
    #[serde(default)]
    pub avatar: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Incoming {
    pub id: String,
    #[serde(default, deserialize_with = "nullable")]
    pub sender: Person,
    #[serde(default, deserialize_with = "nullable")]
    pub sent_at: i64,
    #[serde(default, deserialize_with = "nullable")]
    pub text: String,
    #[serde(default, deserialize_with = "nullable")]
    pub outbound: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub read: bool,
    #[serde(default)]
    pub reply_to: Option<Quoted>,
    #[serde(default, deserialize_with = "nullable")]
    pub files: Vec<File>,
    #[serde(default, deserialize_with = "nullable")]
    pub backfill: bool,
}

#[derive(Deserialize)]
pub(crate) struct Quoted {
    #[serde(default, deserialize_with = "nullable")]
    pub message: String,
    #[serde(default, deserialize_with = "nullable")]
    pub sender_name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub text: String,
}

#[derive(Deserialize)]
pub(crate) struct File {
    pub media: String,
    #[serde(default, deserialize_with = "nullable")]
    pub name: String,
    #[serde(default, deserialize_with = "nullable")]
    pub mime: String,
    #[serde(default, deserialize_with = "nullable")]
    pub size: i64,
}
