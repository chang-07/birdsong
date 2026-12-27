//! The WebSocket protocol between a device and `birdsong-relay`. Shared by the
//! client transport and the server so there is one definition of the wire.
//!
//! * Control messages are JSON text messages tagged by `"t"`.
//! * Sealed frames travel as binary messages. Client → relay: the frame itself (the
//!   relay reads the recipient from the header). Relay → client: an 8-byte big-endian
//!   delivery id followed by the frame. The client acknowledges delivery ids with
//!   [`ClientMsg::Ack`]; the relay deletes acknowledged frames.
//!
//! Login: on connect the relay sends [`ServerMsg::Challenge`]. The client answers
//! with [`ClientMsg::Auth`], signing [`auth_message`] with its Ed25519 key. The relay
//! checks the signature and that the device id is derived from the key.

use serde::{Deserialize, Serialize};

use crate::crypto::DeviceId;

pub const RELAY_PROTOCOL: u16 = 1;
/// The WebSocket path on the relay.
pub const WS_PATH: &str = "/v1/ws";

/// The bytes a device signs to log in.
pub fn auth_message(nonce: &[u8], device: &DeviceId) -> Vec<u8> {
    [b"birdsong-relay-auth-v1".as_slice(), nonce, &device.0].concat()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    Auth {
        proto: u16,
        device: DeviceId,
        #[serde(with = "crate::b64::arr32")]
        public_key: [u8; 32],
        #[serde(with = "crate::b64::bytes")]
        signature: Vec<u8>,
    },
    /// Delivery ids that may be deleted.
    Ack { ids: Vec<u64> },
    /// Allow frames between this device and `peer` (both directions).
    Grant { peer: DeviceId },
    /// Remove the grant and delete frames waiting for this device from `peer`.
    Revoke { peer: DeviceId },
    /// Accept pair requests that present a token with this SHA-256 until `expires_at`
    /// (unix seconds).
    PairOpen {
        #[serde(with = "crate::b64::arr32")]
        token_hash: [u8; 32],
        expires_at: u64,
    },
    /// Post a pair-request frame to the hub that opened the slot.
    PairPost {
        #[serde(with = "crate::b64::arr32")]
        token: [u8; 32],
        #[serde(with = "crate::b64::bytes")]
        frame: Vec<u8>,
    },
    /// Register (or clear, with `None`) an APNs token to be woken when frames wait.
    PushToken { token: Option<String> },
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    Challenge {
        proto: u16,
        #[serde(with = "crate::b64::bytes")]
        nonce: Vec<u8>,
    },
    /// Logged in. `queued` frames are about to be delivered.
    Ready { queued: u64 },
    /// A request failed. `to` names the recipient of a refused frame, when known.
    Error {
        code: RelayErrorCode,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<DeviceId>,
    },
    Pong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayErrorCode {
    BadRequest,
    AuthFailed,
    NotAuthorized,
    QuotaExceeded,
    RateLimited,
    TooLarge,
    UnsupportedVersion,
    Internal,
    #[serde(other)]
    Other,
}

/// Splits a relay → client binary message into delivery id and frame.
pub fn split_delivery(msg: &[u8]) -> Option<(u64, &[u8])> {
    let id = u64::from_be_bytes(msg.get(..8)?.try_into().ok()?);
    Some((id, msg.get(8..)?))
}

pub fn join_delivery(id: u64, frame: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + frame.len());
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(frame);
    out
}
