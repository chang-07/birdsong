//! Picks the transport from the user's choice.
//!
//! The phone uses one mode at a time ([`phone_transport`]). The hub may listen on
//! several at once ([`hub_transport`]) so phones in different modes all reach it;
//! with more than one mode it returns a [`FanInTransport`].

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::fanin::FanInTransport;
use super::{Transport, TransportError};
use crate::crypto::{DeviceId, Identity, PublicIdentity};

/// How a device reaches its peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    /// Through `birdsong-relay` (WebSocket). Works when the Mac sleeps: the relay
    /// keeps frames and can wake the phone.
    Relay,
    /// Directly between devices over iroh, on the LAN or across the internet.
    PeerToPeer,
}

impl TransportMode {
    /// Whether this build includes the mode.
    pub fn available(self) -> bool {
        match self {
            Self::Relay => cfg!(feature = "relay-client"),
            Self::PeerToPeer => cfg!(feature = "p2p-core"),
        }
    }
}

/// Settings for each mode. Fields for modes this build lacks are absent.
#[derive(Debug, Clone, Default)]
pub struct TransportOptions {
    #[cfg(feature = "relay-client")]
    pub relay: super::relay::RelayConfig,
    /// `None`: [`IrohConfig::hub`](super::p2p::IrohConfig::hub) on the hub,
    /// [`IrohConfig::phone`](super::p2p::IrohConfig::phone) on a phone.
    #[cfg(feature = "p2p-core")]
    pub p2p: Option<super::p2p::IrohConfig>,
}

fn unavailable(mode: TransportMode) -> TransportError {
    TransportError::Other(format!("this build has no {mode:?} transport"))
}

/// The hub's transport. `paired` are the devices already paired (from
/// `HubState::devices`): the P2P transport keeps its allow-list in memory, so it
/// must learn them again at every start. The relay keeps its grants itself.
pub async fn hub_transport(
    modes: &[TransportMode],
    identity: &Identity,
    paired: &[DeviceId],
    options: &TransportOptions,
) -> Result<Arc<dyn Transport>, TransportError> {
    let mut parts: Vec<Arc<dyn Transport>> = Vec::new();
    let mut seen = Vec::new();
    for &mode in modes {
        if !seen.contains(&mode) {
            seen.push(mode);
            parts.push(hub_part(mode, identity, paired, options).await?);
        }
    }
    match parts.len() {
        0 => Err(TransportError::Other("no transport mode chosen".into())),
        1 => parts.pop().ok_or_else(|| TransportError::Other("no transport mode chosen".into())),
        _ => Ok(Arc::new(FanInTransport::new(parts)?)),
    }
}

async fn hub_part(
    mode: TransportMode,
    identity: &Identity,
    paired: &[DeviceId],
    options: &TransportOptions,
) -> Result<Arc<dyn Transport>, TransportError> {
    let _ = (identity, paired, options);
    match mode {
        #[cfg(feature = "relay-client")]
        TransportMode::Relay => Ok(Arc::new(super::relay::RelayTransport::start(identity, options.relay.clone()))),
        #[cfg(feature = "p2p-core")]
        TransportMode::PeerToPeer => {
            let config = options.p2p.clone().unwrap_or_else(super::p2p::IrohConfig::hub);
            let t = super::p2p::IrohTransport::start(identity, config).await?;
            for &d in paired {
                t.authorize_peer(d).await?;
            }
            Ok(Arc::new(t))
        }
        #[allow(unreachable_patterns)]
        other => Err(unavailable(other)),
    }
}

/// A phone's transport to its hub. `hub` is the hub's public identity and
/// `p2p_hint` the hint, both from the pairing offer or the saved `HubLink`.
pub async fn phone_transport(
    mode: TransportMode,
    identity: &Identity,
    hub: &PublicIdentity,
    p2p_hint: Option<&str>,
    options: &TransportOptions,
) -> Result<Arc<dyn Transport>, TransportError> {
    let _ = (identity, hub, p2p_hint, options);
    match mode {
        #[cfg(feature = "relay-client")]
        TransportMode::Relay => Ok(Arc::new(super::relay::RelayTransport::start(identity, options.relay.clone()))),
        #[cfg(feature = "p2p-core")]
        TransportMode::PeerToPeer => {
            let config = options.p2p.clone().unwrap_or_else(super::p2p::IrohConfig::phone);
            let t = super::p2p::IrohTransport::start(identity, config).await?;
            t.add_peer(&hub.sign, p2p_hint)?;
            Ok(Arc::new(t))
        }
        #[allow(unreachable_patterns)]
        other => Err(unavailable(other)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn mode_serde_names() {
        assert_eq!(serde_json::to_string(&TransportMode::PeerToPeer).unwrap(), "\"peer_to_peer\"");
        assert_eq!(serde_json::from_str::<TransportMode>("\"relay\"").unwrap(), TransportMode::Relay);
    }
}
