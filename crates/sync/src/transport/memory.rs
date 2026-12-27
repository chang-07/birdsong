//! An in-process transport for tests. It behaves like the relay: frames for an
//! offline device wait in a mailbox, frames between unpaired devices are refused
//! unless they come with an open pairing slot's token, and revoked links are cut.
//! Tests can also take devices offline, drop frames and tamper with frames.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc};

use super::{ConnectionState, Inbound, Transport, TransportError, TransportEvent};
use crate::crypto::DeviceId;
use crate::frame::{FrameHeader, MAX_FRAME_LEN};
use crate::pairing::PairingSlot;

type Tamper = Box<dyn FnMut(&mut Vec<u8>) + Send>;

struct Node {
    tx: mpsc::UnboundedSender<Inbound>,
    online: bool,
    mailbox: VecDeque<Inbound>,
    events: broadcast::Sender<TransportEvent>,
}

#[derive(Default)]
struct Net {
    nodes: HashMap<DeviceId, Node>,
    /// Unordered pairs allowed to talk.
    grants: HashSet<(DeviceId, DeviceId)>,
    /// token hash → hub that opened the slot.
    slots: HashMap<[u8; 32], DeviceId>,
    drop_next: usize,
    tamper: Option<Tamper>,
    delivered: usize,
}

fn link(a: DeviceId, b: DeviceId) -> (DeviceId, DeviceId) {
    if a <= b { (a, b) } else { (b, a) }
}

impl Net {
    fn deliver(&mut self, from: DeviceId, to: DeviceId, mut frame: Vec<u8>) -> Result<(), TransportError> {
        if frame.len() > MAX_FRAME_LEN {
            return Err(TransportError::TooLarge);
        }
        if self.drop_next > 0 {
            self.drop_next -= 1;
            return Ok(());
        }
        if let Some(t) = self.tamper.as_mut() {
            t(&mut frame);
        }
        let node = self.nodes.get_mut(&to).ok_or_else(|| TransportError::Rejected("unknown recipient".into()))?;
        let inbound = Inbound { from, frame };
        if node.online {
            let _ = node.tx.send(inbound);
        } else {
            node.mailbox.push_back(inbound);
        }
        self.delivered += 1;
        Ok(())
    }
}

/// The shared "network" that memory transports attach to.
#[derive(Clone, Default)]
pub struct MemoryNetwork {
    net: Arc<Mutex<Net>>,
}

impl MemoryNetwork {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a device, online.
    pub fn connect(&self, id: DeviceId) -> MemoryTransport {
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(64);
        let mut net = self.net.lock();
        let mailbox = net.nodes.remove(&id).map(|n| n.mailbox).unwrap_or_default();
        for m in mailbox {
            let _ = tx.send(m);
        }
        net.nodes.insert(id, Node { tx, online: true, mailbox: VecDeque::new(), events: events.clone() });
        MemoryTransport { id, net: self.net.clone(), rx: AsyncMutex::new(rx), events }
    }

    /// Takes a device off the network (its frames wait in its mailbox) or brings it
    /// back (the mailbox is delivered and a `Connected` event fires).
    pub fn set_online(&self, id: DeviceId, online: bool) {
        let mut net = self.net.lock();
        if let Some(node) = net.nodes.get_mut(&id) {
            node.online = online;
            if online {
                while let Some(m) = node.mailbox.pop_front() {
                    let _ = node.tx.send(m);
                }
            }
            let state = if online { ConnectionState::Connected } else { ConnectionState::Disconnected };
            let _ = node.events.send(TransportEvent::State(state));
        }
    }

    /// Silently drops the next `n` frames.
    pub fn drop_next(&self, n: usize) {
        self.net.lock().drop_next = n;
    }

    /// Runs `f` on every frame in flight until [`MemoryNetwork::clear_tamper`].
    pub fn tamper(&self, f: impl FnMut(&mut Vec<u8>) + Send + 'static) {
        self.net.lock().tamper = Some(Box::new(f));
    }

    pub fn clear_tamper(&self) {
        self.net.lock().tamper = None;
    }

    /// Delivers a raw frame as if `from` had sent it, bypassing grants (an attacker
    /// that controls the relay).
    pub fn inject(&self, from: DeviceId, to: DeviceId, frame: Vec<u8>) {
        let _ = self.net.lock().deliver(from, to, frame);
    }

    /// Frames waiting for an offline device.
    pub fn mailbox_len(&self, id: DeviceId) -> usize {
        self.net.lock().nodes.get(&id).map(|n| n.mailbox.len()).unwrap_or(0)
    }

    pub fn delivered(&self) -> usize {
        self.net.lock().delivered
    }

    pub fn authorized(&self, a: DeviceId, b: DeviceId) -> bool {
        self.net.lock().grants.contains(&link(a, b))
    }
}

pub struct MemoryTransport {
    id: DeviceId,
    net: Arc<Mutex<Net>>,
    rx: AsyncMutex<mpsc::UnboundedReceiver<Inbound>>,
    events: broadcast::Sender<TransportEvent>,
}

impl MemoryTransport {
    /// The next frame if one is already queued; never waits.
    pub fn try_recv(&self) -> Option<Inbound> {
        self.rx.try_lock().ok()?.try_recv().ok()
    }

    /// Frames delivered to this device and not yet received.
    pub fn queued(&self) -> usize {
        self.rx.try_lock().map(|r| r.len()).unwrap_or(0)
    }
}

#[async_trait]
impl Transport for MemoryTransport {
    fn local_id(&self) -> DeviceId {
        self.id
    }

    async fn send(&self, to: DeviceId, frame: Vec<u8>) -> Result<(), TransportError> {
        let mut net = self.net.lock();
        let online = net.nodes.get(&self.id).map(|n| n.online).ok_or(TransportError::Closed)?;
        if !online {
            return Err(TransportError::NotConnected);
        }
        let from = FrameHeader::parse(&frame).map(|h| h.sender).unwrap_or(self.id);
        if from != self.id {
            return Err(TransportError::Rejected("sender does not match this device".into()));
        }
        if !net.grants.contains(&link(self.id, to)) {
            let _ = self.events.send(TransportEvent::Rejected { to: Some(to), reason: "not authorized".into() });
            return Err(TransportError::Rejected("not authorized".into()));
        }
        net.deliver(self.id, to, frame)
    }

    async fn recv(&self) -> Option<Inbound> {
        self.rx.lock().await.recv().await
    }

    fn subscribe(&self) -> broadcast::Receiver<TransportEvent> {
        self.events.subscribe()
    }

    fn state(&self) -> ConnectionState {
        match self.net.lock().nodes.get(&self.id) {
            Some(n) if n.online => ConnectionState::Connected,
            Some(_) => ConnectionState::Disconnected,
            None => ConnectionState::Closed,
        }
    }

    async fn authorize_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        self.net.lock().grants.insert(link(self.id, peer));
        Ok(())
    }

    async fn revoke_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        let mut net = self.net.lock();
        net.grants.remove(&link(self.id, peer));
        if let Some(node) = net.nodes.get_mut(&self.id) {
            node.mailbox.retain(|m| m.from != peer);
        }
        Ok(())
    }

    async fn open_pairing(&self, slot: &PairingSlot) -> Result<(), TransportError> {
        self.net.lock().slots.insert(slot.token_hash(), self.id);
        Ok(())
    }

    async fn send_pairing(&self, to: DeviceId, slot: &PairingSlot, frame: Vec<u8>) -> Result<(), TransportError> {
        let mut net = self.net.lock();
        if net.slots.get(&slot.token_hash()) != Some(&to) {
            return Err(TransportError::Rejected("no such pairing slot".into()));
        }
        net.deliver(self.id, to, frame)
    }

    async fn close(&self) {
        self.net.lock().nodes.remove(&self.id);
        let _ = self.events.send(TransportEvent::State(ConnectionState::Closed));
    }
}
