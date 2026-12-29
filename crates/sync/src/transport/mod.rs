//! Transports move sealed frames between paired devices. They never see plaintext.
//!
//! # Contract for implementers
//!
//! A transport is a dumb, best-effort pipe. The sync protocol above it is
//! idempotent and resumable, so a transport may:
//!
//! - **lose** frames (the hub resends from the phone's cursor after the next
//!   `Hello`, and the phone retries commands until it sees a result);
//! - **duplicate** frames (the receiving [`SecureChannel`](crate::frame::SecureChannel)
//!   drops replays);
//! - **reorder** frames (replay window of 512 frames; batches carry `from` cursors
//!   and snapshot part numbers, so out-of-order data is detected and re-requested).
//!
//! A transport must:
//!
//! - carry each frame as an opaque byte string of up to
//!   [`MAX_FRAME_LEN`](crate::frame::MAX_FRAME_LEN) bytes, unchanged;
//! - report the sender's [`DeviceId`] with each inbound frame. It may take it from
//!   the frame header ([`FrameHeader::parse`](crate::frame::FrameHeader::parse));
//!   the receiver checks it against the AEAD anyway;
//! - deliver frames only to the device named as recipient;
//! - emit [`TransportEvent::State`] when it connects or loses its connection, so the
//!   phone knows when to send `Hello` again;
//! - after [`Transport::revoke_peer`], stop carrying frames to and from that peer
//!   (the hub also drops it, so this is defence in depth);
//! - never log frame contents.
//!
//! Implementations: [`memory`] (tests), `relay` (feature `relay-client`), `p2p`
//! (feature `p2p`, iroh), and [`fanin::FanInTransport`], which joins several so a
//! hub can listen in more than one [`TransportMode`] at once.

use async_trait::async_trait;
use thiserror::Error;
use tokio::sync::broadcast;

use crate::crypto::DeviceId;
use crate::pairing::PairingSlot;

pub mod fanin;
pub mod memory;
pub mod mode;
#[cfg(feature = "p2p-core")]
pub mod p2p;
#[cfg(feature = "relay-client")]
pub mod relay;

pub use mode::{TransportMode, TransportOptions, hub_transport, phone_transport};

/// One frame that arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inbound {
    pub from: DeviceId,
    pub frame: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectionState {
    /// Trying to reach the relay or the peer.
    Connecting,
    /// Frames can flow. For the relay: logged in. For P2P: at least one path is up.
    Connected,
    /// Not connected; the transport keeps retrying on its own.
    Disconnected,
    /// [`Transport::close`] was called. No more frames.
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportEvent {
    State(ConnectionState),
    /// The far side refused a frame we sent (not authorized, over quota, too large).
    Rejected { to: Option<DeviceId>, reason: String },
    /// A peer became directly reachable (P2P only; the relay does not report presence).
    PeerOnline(DeviceId),
    PeerOffline(DeviceId),
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum TransportError {
    #[error("not connected")]
    NotConnected,
    #[error("closed")]
    Closed,
    #[error("frame too large")]
    TooLarge,
    #[error("send queue full")]
    Backpressure,
    #[error("rejected: {0}")]
    Rejected(String),
    #[error("{0}")]
    Other(String),
}

/// Moves sealed frames between this device and its paired peers.
///
/// All methods take `&self`; implementations use interior mutability so one
/// transport can be shared (`Arc<dyn Transport>`) by a reader and a writer task.
#[async_trait]
pub trait Transport: Send + Sync + 'static {
    /// This device.
    fn local_id(&self) -> DeviceId;

    /// Hands a sealed frame to the transport for `to`. `Ok` means accepted for
    /// delivery, not delivered. Returns `NotConnected` or `Backpressure` instead of
    /// blocking for long; callers treat errors as a lost frame.
    async fn send(&self, to: DeviceId, frame: Vec<u8>) -> Result<(), TransportError>;

    /// The next inbound frame from any peer. `None` once the transport is closed.
    /// Only one task should call this.
    async fn recv(&self) -> Option<Inbound>;

    /// Connection and peer events. Each call returns a new receiver.
    fn subscribe(&self) -> broadcast::Receiver<TransportEvent>;

    fn state(&self) -> ConnectionState;

    /// Hub only: allow frames between this device and `peer` (called right after a
    /// pairing is accepted, before the accept frame is sent).
    async fn authorize_peer(&self, _peer: DeviceId) -> Result<(), TransportError> {
        Ok(())
    }

    /// Stop carrying frames between this device and `peer`, and drop any frames
    /// stored for this device from it.
    async fn revoke_peer(&self, _peer: DeviceId) -> Result<(), TransportError> {
        Ok(())
    }

    /// Hub only: accept pair requests presented with `slot`'s token until it expires.
    async fn open_pairing(&self, _slot: &PairingSlot) -> Result<(), TransportError> {
        Ok(())
    }

    /// Hub only: stop accepting pair requests for every slot opened so far (the
    /// person cancelled pairing). A relay keeps its slot until it expires; the hub
    /// ignores what still arrives through it.
    async fn close_pairing(&self) -> Result<(), TransportError> {
        Ok(())
    }

    /// Hub only: get ready to make a pairing offer, waiting at most `timeout`. The
    /// P2P transport waits until it reaches its home relay, so the hint holds the
    /// relay URL. Returns false when it is not ready in time (the offer still works
    /// on the same network).
    async fn prepare_pairing(&self, _timeout: std::time::Duration) -> bool {
        true
    }

    /// Phone only: send a pair-request frame to a hub that has not authorized this
    /// device yet, proving knowledge of the pairing secret with `slot`'s token.
    async fn send_pairing(&self, to: DeviceId, _slot: &PairingSlot, frame: Vec<u8>) -> Result<(), TransportError> {
        self.send(to, frame).await
    }

    /// Phone only: register a push token (APNs) so a relay can wake the app when a
    /// frame waits. Transports without push ignore it.
    async fn register_push_token(&self, _token: &str) -> Result<(), TransportError> {
        Ok(())
    }

    /// Hub only: how a phone can reach this device directly, for
    /// [`PairingOffer::p2p_hint`](crate::pairing::PairingOffer::p2p_hint). `None`
    /// for transports that need no hint.
    fn pairing_hint(&self) -> Option<String> {
        None
    }

    /// The mode frames from `peer` arrived in: the transport's own mode, or for a
    /// [`fanin::FanInTransport`] the part the peer was last heard on. `None` when
    /// unknown (never heard, or a test transport).
    fn peer_mode(&self, _peer: DeviceId) -> Option<TransportMode> {
        None
    }

    async fn close(&self);
}

#[async_trait]
impl<T: Transport + ?Sized> Transport for std::sync::Arc<T> {
    fn local_id(&self) -> DeviceId {
        (**self).local_id()
    }
    async fn send(&self, to: DeviceId, frame: Vec<u8>) -> Result<(), TransportError> {
        (**self).send(to, frame).await
    }
    async fn recv(&self) -> Option<Inbound> {
        (**self).recv().await
    }
    fn subscribe(&self) -> broadcast::Receiver<TransportEvent> {
        (**self).subscribe()
    }
    fn state(&self) -> ConnectionState {
        (**self).state()
    }
    async fn authorize_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        (**self).authorize_peer(peer).await
    }
    async fn revoke_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        (**self).revoke_peer(peer).await
    }
    async fn open_pairing(&self, slot: &PairingSlot) -> Result<(), TransportError> {
        (**self).open_pairing(slot).await
    }
    async fn send_pairing(&self, to: DeviceId, slot: &PairingSlot, frame: Vec<u8>) -> Result<(), TransportError> {
        (**self).send_pairing(to, slot, frame).await
    }
    async fn close_pairing(&self) -> Result<(), TransportError> {
        (**self).close_pairing().await
    }
    async fn prepare_pairing(&self, timeout: std::time::Duration) -> bool {
        (**self).prepare_pairing(timeout).await
    }
    async fn register_push_token(&self, token: &str) -> Result<(), TransportError> {
        (**self).register_push_token(token).await
    }
    fn pairing_hint(&self) -> Option<String> {
        (**self).pairing_hint()
    }
    fn peer_mode(&self, peer: DeviceId) -> Option<TransportMode> {
        (**self).peer_mode(peer)
    }
    async fn close(&self) {
        (**self).close().await
    }
}
