//! One transport made of several: the hub listens on the relay and on P2P at the
//! same time, so phones in either mode reach it.
//!
//! * Inbound frames from all parts arrive through one `recv`.
//! * `send` goes out on the part the peer was last heard on. If that fails, or the
//!   peer was never heard, every part is tried and the send succeeds if any part
//!   accepts it. A duplicate frame is harmless: replay protection drops it.
//! * `authorize_peer`, `revoke_peer`, `open_pairing` and `close_pairing` go to
//!   every part; `prepare_pairing` waits for all parts at once.
//! * State is the best state of any part. A `Connected` event from any part is
//!   passed on, so a reconnect in one part still makes a phone send `Hello`.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc};
use tokio::task::JoinHandle;

use super::{ConnectionState, Inbound, Transport, TransportError, TransportEvent};
use crate::crypto::DeviceId;
use crate::pairing::PairingSlot;

pub struct FanInTransport {
    id: DeviceId,
    parts: Vec<Arc<dyn Transport>>,
    routes: Arc<Mutex<HashMap<DeviceId, usize>>>,
    inbound: AsyncMutex<mpsc::Receiver<Inbound>>,
    events: broadcast::Sender<TransportEvent>,
    state: Arc<Mutex<ConnectionState>>,
    tasks: Vec<JoinHandle<()>>,
}

fn rank(s: ConnectionState) -> u8 {
    match s {
        ConnectionState::Connected => 3,
        ConnectionState::Connecting => 2,
        ConnectionState::Disconnected => 1,
        ConnectionState::Closed => 0,
    }
}

fn best(parts: &[Arc<dyn Transport>]) -> ConnectionState {
    parts.iter().map(|p| p.state()).max_by_key(|s| rank(*s)).unwrap_or(ConnectionState::Closed)
}

impl FanInTransport {
    /// Combines `parts`, which must all belong to the same device. Must be called
    /// inside a Tokio runtime.
    pub fn new(parts: Vec<Arc<dyn Transport>>) -> Result<Self, TransportError> {
        let id = parts.first().map(|p| p.local_id()).ok_or_else(|| TransportError::Other("no transports".into()))?;
        if parts.iter().any(|p| p.local_id() != id) {
            return Err(TransportError::Other("transports belong to different devices".into()));
        }
        let (tx, rx) = mpsc::channel(256);
        let (events, _) = broadcast::channel(64);
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let state = Arc::new(Mutex::new(best(&parts)));
        let mut tasks = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            let (part, tx, routes) = (part.clone(), tx.clone(), routes.clone());
            tasks.push(tokio::spawn(async move {
                while let Some(m) = part.recv().await {
                    routes.lock().insert(m.from, i);
                    if tx.send(m).await.is_err() {
                        return;
                    }
                }
            }));
        }
        for (i, part) in parts.iter().enumerate() {
            let mut sub = part.subscribe();
            let (all, events, routes, state) = (parts.clone(), events.clone(), routes.clone(), state.clone());
            tasks.push(tokio::spawn(async move {
                loop {
                    let ev = match sub.recv().await {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return,
                    };
                    match ev {
                        TransportEvent::State(s) => {
                            let agg = best(&all);
                            let mut cur = state.lock();
                            let changed = *cur != agg;
                            *cur = agg;
                            drop(cur);
                            if s == ConnectionState::Connected {
                                let _ = events.send(TransportEvent::State(ConnectionState::Connected));
                            } else if changed {
                                let _ = events.send(TransportEvent::State(agg));
                            }
                        }
                        TransportEvent::PeerOnline(p) => {
                            routes.lock().insert(p, i);
                            let _ = events.send(TransportEvent::PeerOnline(p));
                        }
                        other => {
                            let _ = events.send(other);
                        }
                    }
                }
            }));
        }
        Ok(Self { id, parts, routes, inbound: AsyncMutex::new(rx), events, state, tasks })
    }

    pub fn parts(&self) -> &[Arc<dyn Transport>] {
        &self.parts
    }
}

impl Drop for FanInTransport {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

#[async_trait]
impl Transport for FanInTransport {
    fn local_id(&self) -> DeviceId {
        self.id
    }

    async fn send(&self, to: DeviceId, frame: Vec<u8>) -> Result<(), TransportError> {
        let route = self.routes.lock().get(&to).copied();
        if let Some(part) = route.and_then(|i| self.parts.get(i))
            && part.send(to, frame.clone()).await.is_ok()
        {
            return Ok(());
        }
        let mut result = Err(TransportError::NotConnected);
        for (i, part) in self.parts.iter().enumerate() {
            if Some(i) == route {
                continue;
            }
            match part.send(to, frame.clone()).await {
                Ok(()) => result = Ok(()),
                Err(e) if result.is_err() => result = Err(e),
                Err(_) => {}
            }
        }
        result
    }

    async fn recv(&self) -> Option<Inbound> {
        self.inbound.lock().await.recv().await
    }

    fn subscribe(&self) -> broadcast::Receiver<TransportEvent> {
        self.events.subscribe()
    }

    fn state(&self) -> ConnectionState {
        let s = best(&self.parts);
        *self.state.lock() = s;
        s
    }

    async fn authorize_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        each(&self.parts, |p| async move { p.authorize_peer(peer).await }).await
    }

    async fn revoke_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        self.routes.lock().remove(&peer);
        each(&self.parts, |p| async move { p.revoke_peer(peer).await }).await
    }

    async fn open_pairing(&self, slot: &PairingSlot) -> Result<(), TransportError> {
        each(&self.parts, |p| async move { p.open_pairing(slot).await }).await
    }

    async fn close_pairing(&self) -> Result<(), TransportError> {
        each(&self.parts, |p| async move { p.close_pairing().await }).await
    }

    /// Prepares every part at the same time; true when all are ready.
    async fn prepare_pairing(&self, timeout: std::time::Duration) -> bool {
        let mut set = tokio::task::JoinSet::new();
        for p in &self.parts {
            let p = p.clone();
            set.spawn(async move { p.prepare_pairing(timeout).await });
        }
        let mut all = true;
        while let Some(r) = set.join_next().await {
            all &= r.unwrap_or(false);
        }
        all
    }

    async fn send_pairing(&self, to: DeviceId, slot: &PairingSlot, frame: Vec<u8>) -> Result<(), TransportError> {
        let mut result = Err(TransportError::NotConnected);
        for part in &self.parts {
            match part.send_pairing(to, slot, frame.clone()).await {
                Ok(()) => result = Ok(()),
                Err(e) if result.is_err() => result = Err(e),
                Err(_) => {}
            }
        }
        result
    }

    async fn register_push_token(&self, token: &str) -> Result<(), TransportError> {
        each(&self.parts, |p| async move { p.register_push_token(token).await }).await
    }

    fn pairing_hint(&self) -> Option<String> {
        self.parts.iter().find_map(|p| p.pairing_hint())
    }

    fn peer_mode(&self, peer: DeviceId) -> Option<super::TransportMode> {
        let route = self.routes.lock().get(&peer).copied();
        route.and_then(|i| self.parts.get(i)).and_then(|p| p.peer_mode(peer))
    }

    async fn close(&self) {
        for p in &self.parts {
            p.close().await;
        }
        *self.state.lock() = ConnectionState::Closed;
        let _ = self.events.send(TransportEvent::State(ConnectionState::Closed));
    }
}

/// Runs `f` on every part; succeeds if at least one part succeeds.
async fn each<'a, F, Fut>(parts: &'a [Arc<dyn Transport>], f: F) -> Result<(), TransportError>
where
    F: Fn(&'a Arc<dyn Transport>) -> Fut,
    Fut: Future<Output = Result<(), TransportError>>,
{
    let mut result = Err(TransportError::Other("no transports".into()));
    for p in parts {
        match f(p).await {
            Ok(()) => result = Ok(()),
            Err(e) => {
                tracing::debug!("transport part failed: {e}");
                if result.is_err() {
                    result = Err(e);
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
    use ::core::prelude::v1::test;

    use super::*;
    use crate::crypto::Identity;
    use crate::transport::memory::MemoryNetwork;

    #[test]
    fn best_state_wins() {
        assert!(rank(ConnectionState::Connected) > rank(ConnectionState::Connecting));
        assert!(rank(ConnectionState::Disconnected) > rank(ConnectionState::Closed));
        assert_eq!(best(&[]), ConnectionState::Closed);
    }

    #[tokio::test]
    async fn merges_inbound_and_routes_replies() {
        let (net_a, net_b) = (MemoryNetwork::new(), MemoryNetwork::new());
        let hub = Identity::generate().unwrap().device_id();
        let (p1, p2) = (Identity::generate().unwrap().device_id(), Identity::generate().unwrap().device_id());
        let hub_a: Arc<dyn Transport> = Arc::new(net_a.connect(hub));
        let hub_b: Arc<dyn Transport> = Arc::new(net_b.connect(hub));
        let fan = FanInTransport::new(vec![hub_a, hub_b]).unwrap();
        let phone1 = net_a.connect(p1);
        let phone2 = net_b.connect(p2);
        fan.authorize_peer(p1).await.unwrap();
        fan.authorize_peer(p2).await.unwrap();
        assert!(net_a.authorized(hub, p1) && net_b.authorized(hub, p2));

        phone1.send(hub, b"one".to_vec()).await.unwrap();
        phone2.send(hub, b"two".to_vec()).await.unwrap();
        let mut got = [fan.recv().await.unwrap(), fan.recv().await.unwrap()];
        got.sort_by_key(|m| m.frame.clone());
        assert_eq!(got[0].from, p1);
        assert_eq!(got[1].from, p2);

        // Replies go out on the network each phone used.
        fan.send(p1, b"r1".to_vec()).await.unwrap();
        fan.send(p2, b"r2".to_vec()).await.unwrap();
        assert_eq!(phone1.try_recv().unwrap().frame, b"r1");
        assert_eq!(phone2.try_recv().unwrap().frame, b"r2");
        assert_eq!(fan.state(), ConnectionState::Connected);

        // Memory parts report no mode; a part that does is asked for its own peers only.
        assert_eq!(fan.peer_mode(p1), None);
        assert!(fan.prepare_pairing(std::time::Duration::from_millis(10)).await);
        fan.close_pairing().await.unwrap();

        fan.revoke_peer(p1).await.unwrap();
        assert!(!net_a.authorized(hub, p1));
        assert!(fan.send(p1, b"x".to_vec()).await.is_err());
    }
}
