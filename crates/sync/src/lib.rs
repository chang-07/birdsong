//! End-to-end encrypted sync between the Birdsong Mac (the hub) and paired phones.
//!
//! * [`pairing`]: QR-code pairing that derives per-device link keys.
//! * [`frame`]: the sealed frame format and the per-link [`frame::SecureChannel`].
//! * [`protocol`]: the messages inside frames (snapshot, changes, commands).
//! * [`transport`]: the [`transport::Transport`] trait, an in-memory transport for
//!   tests, the relay client (feature `relay-client`), the iroh peer-to-peer
//!   transport (feature `p2p`) and a fan-in that joins several.
//! * [`hub`] (feature `hub`): the Mac side, reading `birdsong-core`'s store.
//! * [`replica`]: the phone side.
//! * [`relay_proto`]: the device ↔ relay wire protocol, shared with `birdsong-relay`.
//!
//! `docs/sync-protocol.md` describes the protocol in full.

mod b64;
#[cfg(feature = "hub")]
mod convert;
pub mod crypto;
mod error;
pub mod frame;
#[cfg(feature = "hub")]
pub mod hub;
pub mod pairing;
pub mod protocol;
pub mod relay_proto;
pub mod replica;
mod state_file;
pub mod transport;

pub use crypto::{DeviceId, Identity, PublicIdentity};
pub use error::SyncError;
pub use pairing::{PairingOffer, PairingSlot};
pub use protocol::{Command, CommandOutcome, Cursor, PROTOCOL_VERSION, ReplicaPolicy};
pub use transport::{ConnectionState, Inbound, Transport, TransportError, TransportEvent, TransportMode};
