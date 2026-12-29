use thiserror::Error;

use crate::crypto::DeviceId;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("crypto: {0}")]
    Crypto(String),
    /// A frame that is malformed, fails authentication, or is a replay. Such frames
    /// are dropped; the sender is not told why.
    #[error("bad frame: {0}")]
    BadFrame(&'static str),
    #[error("frame from unknown or revoked device {0}")]
    UnknownPeer(DeviceId),
    #[error("pairing: {0}")]
    Pairing(String),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("unsupported protocol version {0}")]
    Version(u16),
    #[error("transport: {0}")]
    Transport(#[from] crate::transport::TransportError),
    #[error("store: {0}")]
    Store(String),
    #[error("replica: {0}")]
    Replica(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(feature = "hub")]
impl From<birdsong_core::StoreError> for SyncError {
    fn from(e: birdsong_core::StoreError) -> Self {
        Self::Store(e.to_string())
    }
}
