//! The peer-to-peer transport: direct QUIC connections between devices over
//! [iroh](https://iroh.computer), on the same Wi-Fi or across the internet with NAT
//! hole punching.
//!
//! * **Identity.** The iroh secret key is the device's Ed25519 signing key
//!   ([`Identity::ed25519_secret`]), so the iroh `EndpointId` is the device's public
//!   signing key and [`DeviceId::from_sign_key`] maps it to the device id. QUIC/TLS
//!   authenticates that key on every connection; no extra handshake is needed.
//! * **Access control.** Only authorized peers ([`Transport::authorize_peer`],
//!   [`IrohTransport::add_peer`]) may exchange data frames. An unknown device may
//!   connect only while a pairing slot is open, and may then send pair requests that
//!   carry the slot's token, nothing else. It is cut off after
//!   [`IrohConfig::pairing_wait`] unless the hub authorizes it.
//! * **Wire format.** ALPN [`ALPN`]. Each side opens one unidirectional stream per
//!   connection and writes records: `0x01 | u32 BE length | frame` for data,
//!   `0x02 | token (32 bytes) | u32 BE length | frame` for a pair request, or `0x03`
//!   (welcome). The accepting side sends the welcome first once it has authorized the
//!   dialer; the dialer counts the link as up (and emits `Connected`) only then, so a
//!   refused or revoked device never reports a short-lived connection.
//! * **Paths.** iroh tries direct addresses first (LAN, mDNS, hole punching) and uses
//!   a relay only to set up the connection or when no direct path works. A relay
//!   sees QUIC packets it cannot decrypt, and inside them Birdsong's own sealed frames.
//! * **Reconnects.** For each peer added with [`IrohTransport::add_peer`] (the phone
//!   adds its hub) a task keeps a connection up with exponential backoff. The hub
//!   only listens.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
#[cfg(feature = "p2p-dns")]
use iroh::address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver};
use iroh::endpoint::{BindOpts, Connection, ConnectionError, PortmapperConfig, RecvStream, VarInt, presets};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayMode, RelayUrl, SecretKey};
use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use super::{ConnectionState, Inbound, Transport, TransportError, TransportEvent};
use crate::crypto::{DeviceId, Identity, sha256};
use crate::frame::{FrameHeader, FrameKind, MAX_FRAME_LEN};
use crate::pairing::PairingSlot;

/// The QUIC application protocol for Birdsong sync.
pub const ALPN: &[u8] = b"birdsong/sync/1";

/// The mDNS service name, so Birdsong devices only see each other.
pub const MDNS_SERVICE: &str = "birdsong-sync";

const REC_FRAME: u8 = 1;
const REC_PAIR: u8 = 2;
const REC_WELCOME: u8 = 3;
/// Pair requests one unauthorized connection may deliver.
const MAX_PAIR_FRAMES: u8 = 5;
/// Direct addresses put in a pairing hint (keeps the QR code small).
const MAX_HINT_ADDRS: usize = 6;

const CLOSE_NOT_AUTHORIZED: u32 = 1;
const CLOSE_PROTOCOL: u32 = 2;
const CLOSE_REPLACED: u32 = 3;
const CLOSE_REVOKED: u32 = 4;
const CLOSE_SHUTDOWN: u32 = 5;

/// Which relay servers iroh may use to set up or carry a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayChoice {
    /// iroh's public relays. number 0 (n0.computer), the company that develops
    /// iroh, runs them in North America, Europe and Asia (`*.relay.n0.iroh.link`).
    Public,
    /// Self-hosted `iroh-relay` servers, for example `https://p2p.example.org`.
    Custom(Vec<String>),
    /// No relay: direct paths only (same network, or a reachable address).
    Disabled,
}

/// Local network discovery over mDNS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalDiscovery {
    Off,
    /// Find other Birdsong devices but do not announce this one (the phone).
    Browse,
    /// Announce this device on the local network (the hub).
    Advertise,
}

#[derive(Debug, Clone)]
pub struct IrohConfig {
    pub relays: RelayChoice,
    /// Publish this endpoint's addresses to, and look peers up in, n0's DNS service
    /// (`dns.iroh.link`, signed pkarr records). It lets a phone find the Mac after the
    /// Mac's addresses change.
    pub dns_discovery: bool,
    pub local_discovery: LocalDiscovery,
    /// Ask the router for a port mapping (UPnP, NAT-PMP, PCP).
    pub port_mapping: bool,
    /// The UDP address to listen on. `None`: all interfaces (see `port`).
    pub bind_addr: Option<SocketAddr>,
    /// With no `bind_addr`: the UDP port to listen on, on every IPv4 and IPv6
    /// interface. `None` or `0`: a random free port. The hub keeps the same port
    /// across restarts, so the direct addresses in a phone's saved hint stay valid.
    pub port: Option<u16>,
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
    pub connect_timeout: Duration,
    /// Frames that may wait per connection before `send` returns `Backpressure`.
    pub queue: usize,
    /// How long an unauthorized device may stay connected after it reached an open
    /// pairing slot.
    pub pairing_wait: Duration,
}

impl IrohConfig {
    /// For the Mac: public relays, DNS discovery, announced on the local network.
    pub fn hub() -> Self {
        Self { local_discovery: LocalDiscovery::Advertise, ..Self::phone() }
    }

    /// For a phone: public relays, DNS lookup, mDNS browsing.
    pub fn phone() -> Self {
        Self {
            relays: RelayChoice::Public,
            dns_discovery: true,
            local_discovery: LocalDiscovery::Browse,
            port_mapping: true,
            bind_addr: None,
            port: None,
            reconnect_min: Duration::from_millis(250),
            reconnect_max: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(15),
            queue: 512,
            pairing_wait: Duration::from_secs(120),
        }
    }

    /// Loopback only, nothing on the internet or the LAN. For tests.
    pub fn loopback() -> Self {
        Self {
            relays: RelayChoice::Disabled,
            dns_discovery: false,
            local_discovery: LocalDiscovery::Off,
            port_mapping: false,
            bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            reconnect_min: Duration::from_millis(50),
            reconnect_max: Duration::from_millis(500),
            connect_timeout: Duration::from_secs(5),
            ..Self::phone()
        }
    }

    fn relay_mode(&self) -> Result<RelayMode, TransportError> {
        Ok(match &self.relays {
            RelayChoice::Public => RelayMode::Default,
            RelayChoice::Disabled => RelayMode::Disabled,
            RelayChoice::Custom(urls) => {
                let urls = urls
                    .iter()
                    .map(|u| u.parse::<RelayUrl>().map_err(|e| TransportError::Other(format!("bad relay URL: {e}"))))
                    .collect::<Result<Vec<_>, _>>()?;
                if urls.is_empty() { RelayMode::Disabled } else { RelayMode::custom(urls) }
            }
        })
    }
}

impl Default for IrohConfig {
    fn default() -> Self {
        Self::phone()
    }
}

/// How to reach a hub: what goes in [`PairingOffer::p2p_hint`](crate::PairingOffer::p2p_hint).
///
/// Text form: `iroh1;r=<relay URL>;a=<ip:port>;a=<ip:port>`. The endpoint id is not
/// in it: it is the hub's signing key, which the offer already carries. Unknown
/// fields are ignored so later versions can add some.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct P2pHint {
    pub relay: Option<String>,
    pub addrs: Vec<SocketAddr>,
}

impl P2pHint {
    pub const PREFIX: &'static str = "iroh1";

    pub fn encode(&self) -> String {
        let mut s = String::from(Self::PREFIX);
        if let Some(r) = self.relay.as_deref().filter(|r| !r.contains(';')) {
            s.push_str(";r=");
            s.push_str(r);
        }
        for a in &self.addrs {
            s.push_str(";a=");
            s.push_str(&a.to_string());
        }
        s
    }

    pub fn decode(text: &str) -> Option<Self> {
        let mut parts = text.trim().split(';');
        if parts.next()? != Self::PREFIX {
            return None;
        }
        let mut hint = Self::default();
        for p in parts {
            match p.split_once('=') {
                Some(("r", url)) if !url.is_empty() => hint.relay = Some(url.to_string()),
                Some(("a", addr)) => {
                    if let Ok(a) = addr.parse() {
                        hint.addrs.push(a);
                    }
                }
                _ => {}
            }
        }
        Some(hint)
    }

    fn endpoint_addr(&self, key: PublicKey) -> EndpointAddr {
        let mut addr = EndpointAddr::new(key);
        if let Some(url) = self.relay.as_deref().and_then(|r| r.parse::<RelayUrl>().ok()) {
            addr = addr.with_relay_url(url);
        }
        for a in &self.addrs {
            addr = addr.with_ip_addr(*a);
        }
        addr
    }
}

enum Out {
    Welcome,
    Frame(Vec<u8>),
    Pair { token: [u8; 32], frame: Vec<u8> },
}

struct Link {
    conn_id: usize,
    conn: Connection,
    out: mpsc::Sender<Out>,
    /// We opened this connection.
    dialed: bool,
    /// Data frames may flow: for an accepted connection, the peer is authorized and
    /// was welcomed; for a dialed one, the peer's welcome arrived.
    ready: bool,
    /// The QUIC close code used once the send queue is drained and the link ends.
    close_code: Arc<AtomicU32>,
}

struct DialPeer {
    addr: EndpointAddr,
    kick: Arc<Notify>,
    task: Option<JoinHandle<()>>,
}

struct Inner {
    closed: bool,
    state: ConnectionState,
    ever_connected: bool,
    allowed: HashSet<DeviceId>,
    dial: HashMap<DeviceId, DialPeer>,
    links: HashMap<DeviceId, Link>,
    /// Open pairing slots: token hash, expiry (unix seconds).
    slots: Vec<([u8; 32], u64)>,
}

struct Shared {
    id: DeviceId,
    endpoint: Endpoint,
    config: IrohConfig,
    inbound: mpsc::Sender<Inbound>,
    events: broadcast::Sender<TransportEvent>,
    inner: Mutex<Inner>,
    link_changed: Notify,
}

/// Direct device-to-device transport over iroh. See the module docs.
pub struct IrohTransport {
    shared: Arc<Shared>,
    inbound: AsyncMutex<mpsc::Receiver<Inbound>>,
    closed: watch::Sender<bool>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn peer_of(key: &PublicKey) -> DeviceId {
    DeviceId::from_sign_key(key.as_bytes())
}

fn close_conn(conn: &Connection, code: u32, reason: &[u8]) {
    conn.close(VarInt::from_u32(code), reason);
}

impl IrohTransport {
    /// Binds the endpoint and starts accepting connections. Must be called inside a
    /// Tokio runtime.
    pub async fn start(identity: &Identity, config: IrohConfig) -> Result<Self, TransportError> {
        let secret = SecretKey::from_bytes(&identity.ed25519_secret());
        let mut builder = Endpoint::builder(presets::Minimal)
            .secret_key(secret)
            .alpns(vec![ALPN.to_vec()])
            .relay_mode(config.relay_mode()?);
        if !config.port_mapping {
            builder = builder.portmapper_config(PortmapperConfig::Disabled);
        }
        #[cfg(feature = "p2p-dns")]
        if config.dns_discovery {
            builder = builder
                .address_lookup(PkarrPublisher::n0_dns())
                .address_lookup(PkarrResolver::n0_dns())
                .address_lookup(DnsAddressLookup::n0_dns());
        }
        #[cfg(feature = "p2p-mdns")]
        if config.local_discovery != LocalDiscovery::Off {
            builder = builder.address_lookup(
                iroh_mdns_address_lookup::MdnsAddressLookup::builder()
                    .service_name(MDNS_SERVICE)
                    .advertise(config.local_discovery == LocalDiscovery::Advertise),
            );
        }
        let bad = |e: iroh::endpoint::InvalidSocketAddr| TransportError::Other(format!("bad bind address: {e}"));
        if let Some(addr) = config.bind_addr {
            builder = builder.clear_ip_transports().bind_addr(addr).map_err(bad)?;
        } else if let Some(port) = config.port.filter(|p| *p != 0) {
            // IPv6 is optional: a network without it must not stop the endpoint.
            builder = builder
                .clear_ip_transports()
                .bind_addr(SocketAddr::from(([0, 0, 0, 0], port)))
                .map_err(bad)?
                .bind_addr_with_opts(SocketAddr::from(([0u16; 8], port)), BindOpts::default().set_is_required(false))
                .map_err(bad)?;
        }
        let endpoint = builder.bind().await.map_err(|e| TransportError::Other(format!("iroh bind failed: {e}")))?;

        let (in_tx, in_rx) = mpsc::channel(256);
        let (events, _) = broadcast::channel(64);
        let (closed, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            id: identity.device_id(),
            endpoint,
            config,
            inbound: in_tx,
            events,
            inner: Mutex::new(Inner {
                closed: false,
                state: ConnectionState::Connected,
                ever_connected: false,
                allowed: HashSet::new(),
                dial: HashMap::new(),
                links: HashMap::new(),
                slots: Vec::new(),
            }),
            link_changed: Notify::new(),
        });
        let accept_task = tokio::spawn(accept_loop(shared.clone()));
        Ok(Self { shared, inbound: AsyncMutex::new(in_rx), closed, accept_task: Mutex::new(Some(accept_task)) })
    }

    /// Authorizes a peer by its Ed25519 signing key and keeps a connection to it,
    /// reconnecting with backoff. The phone calls this for its hub, with the hint
    /// from the pairing offer (or the saved [`HubLink`](crate::replica::HubLink)).
    pub fn add_peer(&self, sign_key: &[u8; 32], hint: Option<&str>) -> Result<DeviceId, TransportError> {
        let key = PublicKey::from_bytes(sign_key).map_err(|e| TransportError::Other(format!("bad peer key: {e}")))?;
        let peer = peer_of(&key);
        let addr = hint.and_then(P2pHint::decode).unwrap_or_default().endpoint_addr(key);
        let mut inner = self.shared.inner.lock();
        if inner.closed {
            return Err(TransportError::Closed);
        }
        inner.allowed.insert(peer);
        if let Some(d) = inner.dial.get_mut(&peer) {
            d.addr = addr;
            d.kick.notify_one();
        } else {
            let kick = Arc::new(Notify::new());
            let task = tokio::spawn(dial_loop(self.shared.clone(), peer, kick.clone()));
            inner.dial.insert(peer, DialPeer { addr, kick, task: Some(task) });
        }
        self.shared.promote(&mut inner, peer);
        self.shared.update_state(&mut inner);
        Ok(peer)
    }

    /// This endpoint's current addresses as a pairing hint.
    pub fn hint(&self) -> P2pHint {
        let addr = self.shared.endpoint.addr();
        P2pHint {
            relay: addr.relay_urls().next().map(|u| u.to_string()),
            addrs: addr.ip_addrs().filter(|a| !a.ip().is_unspecified()).take(MAX_HINT_ADDRS).copied().collect(),
        }
    }

    /// Waits until the endpoint reaches its home relay, at most `timeout`. Call it
    /// before making a pairing offer so the hint holds a relay URL. Returns false on
    /// timeout (or when relays are off).
    pub async fn wait_online(&self, timeout: Duration) -> bool {
        if self.shared.config.relays == RelayChoice::Disabled {
            return false;
        }
        tokio::time::timeout(timeout, self.shared.endpoint.online()).await.is_ok()
    }

    /// The UDP sockets the endpoint listens on.
    pub fn bound_sockets(&self) -> Vec<SocketAddr> {
        self.shared.endpoint.bound_sockets()
    }

    /// Whether a connection to `peer` is up and authorized.
    pub fn is_connected_to(&self, peer: DeviceId) -> bool {
        self.shared.inner.lock().links.get(&peer).is_some_and(|l| l.ready)
    }

    fn shutdown_now(&self) {
        self.closed.send_replace(true);
        if let Some(t) = self.accept_task.lock().take() {
            t.abort();
        }
        let mut inner = self.shared.inner.lock();
        inner.closed = true;
        for (_, mut d) in inner.dial.drain() {
            if let Some(t) = d.task.take() {
                t.abort();
            }
        }
        for (_, l) in inner.links.drain() {
            close_conn(&l.conn, CLOSE_SHUTDOWN, b"closed");
        }
        inner.state = ConnectionState::Closed;
    }
}

impl Drop for IrohTransport {
    fn drop(&mut self) {
        self.shutdown_now();
        let endpoint = self.shared.endpoint.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { endpoint.close().await });
        }
    }
}

impl Shared {
    fn set_state(&self, inner: &mut Inner, s: ConnectionState) {
        if inner.state == s || inner.state == ConnectionState::Closed {
            return;
        }
        inner.state = s;
        let _ = self.events.send(TransportEvent::State(s));
    }

    /// Connected when a link to an authorized peer is up. A device that dials no
    /// one (the hub) counts as connected as soon as it listens.
    fn update_state(&self, inner: &mut Inner) {
        let s = if inner.links.values().any(|l| l.ready) {
            inner.ever_connected = true;
            ConnectionState::Connected
        } else if inner.dial.is_empty() {
            ConnectionState::Connected
        } else if inner.ever_connected {
            ConnectionState::Disconnected
        } else {
            ConnectionState::Connecting
        };
        self.set_state(inner, s);
    }

    /// An accepted connection from a peer that just became authorized: welcome it.
    fn promote(&self, inner: &mut Inner, peer: DeviceId) {
        if let Some(l) = inner.links.get_mut(&peer)
            && !l.ready
            && !l.dialed
            && l.out.try_send(Out::Welcome).is_ok()
        {
            l.ready = true;
            let _ = self.events.send(TransportEvent::PeerOnline(peer));
        }
    }

    /// The peer we dialed welcomed us.
    fn welcomed(&self, peer: DeviceId, conn_id: usize) {
        let mut inner = self.inner.lock();
        let allowed = inner.allowed.contains(&peer);
        if let Some(l) = inner.links.get_mut(&peer)
            && l.conn_id == conn_id
            && l.dialed
            && !l.ready
            && allowed
        {
            l.ready = true;
            let _ = self.events.send(TransportEvent::PeerOnline(peer));
            self.update_state(&mut inner);
        }
    }

    fn slot_open(inner: &mut Inner) -> bool {
        let now = now_secs();
        inner.slots.retain(|(_, exp)| *exp >= now);
        !inner.slots.is_empty()
    }

    /// Takes a new connection into service. Returns its send queue, or `None` if the
    /// peer is not allowed to connect.
    fn admit(self: &Arc<Self>, conn: Connection, dialed: bool) -> Option<mpsc::Sender<Out>> {
        let peer = peer_of(&conn.remote_id());
        let conn_id = conn.stable_id();
        let (tx, rx) = mpsc::channel(self.config.queue.max(1));
        let close_code = Arc::new(AtomicU32::new(CLOSE_SHUTDOWN));
        let authorized = {
            let mut inner = self.inner.lock();
            if inner.closed {
                close_conn(&conn, CLOSE_SHUTDOWN, b"closed");
                return None;
            }
            let authorized = inner.allowed.contains(&peer);
            if !authorized && !Self::slot_open(&mut inner) {
                drop(inner);
                tracing::debug!("p2p: refused a connection from an unknown device");
                close_conn(&conn, CLOSE_NOT_AUTHORIZED, b"not authorized");
                return None;
            }
            // An accepted, authorized connection is welcomed at once; a dialed one
            // waits for the peer's welcome.
            let ready = authorized && !dialed && tx.try_send(Out::Welcome).is_ok();
            let link = Link { conn_id, conn: conn.clone(), out: tx.clone(), dialed, ready, close_code: close_code.clone() };
            if let Some(old) = inner.links.insert(peer, link) {
                close_conn(&old.conn, CLOSE_REPLACED, b"replaced");
                if old.ready && !ready {
                    let _ = self.events.send(TransportEvent::PeerOffline(peer));
                }
            }
            if ready {
                let _ = self.events.send(TransportEvent::PeerOnline(peer));
            }
            self.update_state(&mut inner);
            authorized
        };
        self.link_changed.notify_waiters();

        let me = self.clone();
        let c = conn.clone();
        tokio::spawn(async move {
            let ended = tokio::select! {
                r = write_loop(c.clone(), rx) => r,
                r = me.read_loop(c.clone(), peer, conn_id) => r,
            };
            if let Err(e) = ended {
                tracing::debug!("p2p: link ended: {e}");
            }
            close_conn(&c, close_code.load(Ordering::Relaxed), b"link ended");
            me.drop_link(peer, conn_id);
        });
        if !authorized && !dialed {
            // Weak, so a pending timer does not keep a closed endpoint (and its port) alive.
            let me = Arc::downgrade(self);
            let wait = self.config.pairing_wait;
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let Some(me) = me.upgrade() else { return };
                let inner = me.inner.lock();
                if let Some(l) = inner.links.get(&peer)
                    && l.conn_id == conn_id
                    && !l.ready
                {
                    close_conn(&l.conn, CLOSE_NOT_AUTHORIZED, b"pairing not completed");
                }
            });
        }
        Some(tx)
    }

    fn drop_link(&self, peer: DeviceId, conn_id: usize) {
        let mut inner = self.inner.lock();
        if inner.links.get(&peer).is_some_and(|l| l.conn_id == conn_id) {
            if inner.links.remove(&peer).is_some_and(|l| l.ready) {
                let _ = self.events.send(TransportEvent::PeerOffline(peer));
            }
            self.update_state(&mut inner);
            if let Some(d) = inner.dial.get(&peer) {
                d.kick.notify_one();
            }
        }
        drop(inner);
        self.link_changed.notify_waiters();
    }

    /// The link was revoked (taken out of the table) and is sending its last frames.
    fn draining(&self, peer: DeviceId, conn_id: usize) -> bool {
        !self.inner.lock().links.get(&peer).is_some_and(|l| l.conn_id == conn_id)
    }

    fn is_authorized(&self, peer: DeviceId) -> bool {
        self.inner.lock().allowed.contains(&peer)
    }

    fn pair_token_ok(&self, token: &[u8; 32]) -> bool {
        let hash = sha256(&[token]);
        let mut inner = self.inner.lock();
        Self::slot_open(&mut inner) && inner.slots.iter().any(|(h, _)| *h == hash)
    }

    async fn read_loop(&self, conn: Connection, peer: DeviceId, conn_id: usize) -> Result<(), String> {
        let mut recv = conn.accept_uni().await.map_err(|e| e.to_string())?;
        let mut pair_frames = 0u8;
        loop {
            let mut tag = [0u8; 1];
            recv.read_exact(&mut tag).await.map_err(|e| e.to_string())?;
            let frame = match tag {
                [REC_FRAME] => {
                    let frame = read_frame(&mut recv, &conn).await?;
                    if !self.is_authorized(peer) {
                        if self.draining(peer, conn_id) {
                            // Revoked: drop what it sends while our last frames drain.
                            continue;
                        }
                        close_conn(&conn, CLOSE_NOT_AUTHORIZED, b"not authorized");
                        return Err("data frame from an unauthorized device".into());
                    }
                    frame
                }
                [REC_WELCOME] => {
                    self.welcomed(peer, conn_id);
                    continue;
                }
                [REC_PAIR] => {
                    let mut token = [0u8; 32];
                    recv.read_exact(&mut token).await.map_err(|e| e.to_string())?;
                    let frame = read_frame(&mut recv, &conn).await?;
                    pair_frames = pair_frames.saturating_add(1);
                    let is_request = FrameHeader::parse(&frame)
                        .is_ok_and(|h| h.kind == FrameKind::PairRequest && h.sender == peer && h.recipient == self.id);
                    if pair_frames > MAX_PAIR_FRAMES || !is_request || !self.pair_token_ok(&token) {
                        // Not a pair request we expect: drop it, and cut off a stranger.
                        if !self.is_authorized(peer) {
                            close_conn(&conn, CLOSE_NOT_AUTHORIZED, b"not authorized");
                            return Err("bad pair request".into());
                        }
                        continue;
                    }
                    frame
                }
                _ => {
                    close_conn(&conn, CLOSE_PROTOCOL, b"bad record");
                    return Err("unknown record type".into());
                }
            };
            if self.inbound.send(Inbound { from: peer, frame }).await.is_err() {
                return Ok(());
            }
        }
    }
}

async fn read_frame(recv: &mut RecvStream, conn: &Connection) -> Result<Vec<u8>, String> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.map_err(|e| e.to_string())?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME_LEN {
        close_conn(conn, CLOSE_PROTOCOL, b"frame too large");
        return Err("frame too large".into());
    }
    let mut frame = vec![0u8; len];
    recv.read_exact(&mut frame).await.map_err(|e| e.to_string())?;
    Ok(frame)
}

fn encode_record(item: &Out) -> Vec<u8> {
    let (tag, token, frame) = match item {
        Out::Welcome => return vec![REC_WELCOME],
        Out::Frame(f) => (REC_FRAME, None, f),
        Out::Pair { token, frame } => (REC_PAIR, Some(token), frame),
    };
    let mut buf = Vec::with_capacity(frame.len() + 37);
    buf.push(tag);
    if let Some(t) = token {
        buf.extend_from_slice(t);
    }
    // Frames are at most MAX_FRAME_LEN (checked in `send`), so this fits.
    buf.extend_from_slice(&u32::try_from(frame.len()).unwrap_or(u32::MAX).to_be_bytes());
    buf.extend_from_slice(frame);
    buf
}

async fn write_loop(conn: Connection, mut rx: mpsc::Receiver<Out>) -> Result<(), String> {
    let mut send = conn.open_uni().await.map_err(|e| e.to_string())?;
    while let Some(item) = rx.recv().await {
        send.write_all(&encode_record(&item)).await.map_err(|e| e.to_string())?;
    }
    // The queue was dropped (revoked). Closing now could drop frames the peer has
    // received but not read yet, so end the stream and let the peer close: it does
    // so once it has read everything. Give up after two seconds.
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
    Ok(())
}

async fn accept_loop(shared: Arc<Shared>) {
    while let Some(incoming) = shared.endpoint.accept().await {
        let shared = shared.clone();
        tokio::spawn(async move {
            match tokio::time::timeout(shared.config.connect_timeout, incoming).await {
                Ok(Ok(conn)) => {
                    shared.admit(conn, false);
                }
                Ok(Err(e)) => tracing::debug!("p2p: incoming connection failed: {e}"),
                Err(_) => tracing::debug!("p2p: incoming connection timed out"),
            }
        });
    }
}

/// Keeps one connection to `peer` up, with exponential backoff between attempts.
async fn dial_loop(shared: Arc<Shared>, peer: DeviceId, kick: Arc<Notify>) {
    let min = shared.config.reconnect_min;
    let max = shared.config.reconnect_max.max(min);
    let mut backoff = min;
    loop {
        let (current, addr) = {
            let inner = shared.inner.lock();
            if inner.closed {
                return;
            }
            let Some(d) = inner.dial.get(&peer) else { return };
            (inner.links.get(&peer).map(|l| l.conn.clone()), d.addr.clone())
        };
        if let Some(conn) = current {
            let since = tokio::time::Instant::now();
            let reason = conn.closed().await;
            if refused(&reason) {
                // The peer does not (or no longer) accept us: retry slowly.
                tracing::debug!("p2p: peer refused the connection");
                let _ = shared.events.send(TransportEvent::Rejected { to: Some(peer), reason: "not authorized".into() });
                backoff = max;
            } else if since.elapsed() > Duration::from_secs(10) {
                backoff = min;
            }
        } else {
            match tokio::time::timeout(shared.config.connect_timeout, shared.endpoint.connect(addr, ALPN)).await {
                Ok(Ok(conn)) => {
                    if shared.admit(conn, true).is_some() {
                        continue;
                    }
                }
                Ok(Err(e)) => tracing::debug!("p2p: connect failed: {e}"),
                Err(_) => tracing::debug!("p2p: connect timed out"),
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(jitter(backoff)) => {}
            _ = kick.notified() => {}
        }
        backoff = backoff.saturating_mul(2).min(max);
    }
}

fn refused(reason: &ConnectionError) -> bool {
    matches!(reason, ConnectionError::ApplicationClosed(c)
        if c.error_code == VarInt::from_u32(CLOSE_NOT_AUTHORIZED) || c.error_code == VarInt::from_u32(CLOSE_REVOKED))
}

/// Up to 25% random jitter so many phones do not reconnect in lockstep.
fn jitter(d: Duration) -> Duration {
    let r: [u8; 2] = crate::crypto::random_bytes().unwrap_or([0, 0]);
    let frac = f64::from(u16::from_be_bytes(r)) / f64::from(u16::MAX) * 0.25;
    d.mul_f64(1.0 + frac)
}

#[async_trait]
impl Transport for IrohTransport {
    fn local_id(&self) -> DeviceId {
        self.shared.id
    }

    fn peer_mode(&self, _peer: DeviceId) -> Option<super::TransportMode> {
        Some(super::TransportMode::PeerToPeer)
    }

    async fn send(&self, to: DeviceId, frame: Vec<u8>) -> Result<(), TransportError> {
        if frame.len() > MAX_FRAME_LEN {
            return Err(TransportError::TooLarge);
        }
        let inner = self.shared.inner.lock();
        if inner.closed {
            return Err(TransportError::Closed);
        }
        if !inner.allowed.contains(&to) {
            let _ = self.shared.events.send(TransportEvent::Rejected { to: Some(to), reason: "not authorized".into() });
            return Err(TransportError::Rejected("not authorized".into()));
        }
        let Some(link) = inner.links.get(&to).filter(|l| l.ready) else {
            if let Some(d) = inner.dial.get(&to) {
                d.kick.notify_one();
            }
            return Err(TransportError::NotConnected);
        };
        link.out.try_send(Out::Frame(frame)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => TransportError::Backpressure,
            mpsc::error::TrySendError::Closed(_) => TransportError::NotConnected,
        })
    }

    async fn recv(&self) -> Option<Inbound> {
        let mut closed = self.closed.subscribe();
        if *closed.borrow() {
            return None;
        }
        let mut rx = self.inbound.lock().await;
        tokio::select! {
            m = rx.recv() => m,
            _ = closed.wait_for(|c| *c) => None,
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<TransportEvent> {
        self.shared.events.subscribe()
    }

    fn state(&self) -> ConnectionState {
        self.shared.inner.lock().state
    }

    async fn authorize_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        let mut inner = self.shared.inner.lock();
        if inner.closed {
            return Err(TransportError::Closed);
        }
        inner.allowed.insert(peer);
        self.shared.promote(&mut inner, peer);
        self.shared.update_state(&mut inner);
        Ok(())
    }

    async fn revoke_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        let mut inner = self.shared.inner.lock();
        inner.allowed.remove(&peer);
        if let Some(mut d) = inner.dial.remove(&peer)
            && let Some(t) = d.task.take()
        {
            t.abort();
        }
        if let Some(l) = inner.links.remove(&peer) {
            // Dropping the queue ends the link once frames already queued (the hub's
            // `revoked` message) are sent; it then closes with the "revoked" code.
            l.close_code.store(CLOSE_REVOKED, Ordering::Relaxed);
            if l.ready {
                let _ = self.shared.events.send(TransportEvent::PeerOffline(peer));
            }
        }
        self.shared.update_state(&mut inner);
        Ok(())
    }

    async fn open_pairing(&self, slot: &PairingSlot) -> Result<(), TransportError> {
        let mut inner = self.shared.inner.lock();
        if inner.closed {
            return Err(TransportError::Closed);
        }
        Shared::slot_open(&mut inner);
        inner.slots.push((slot.token_hash(), slot.expires_at));
        Ok(())
    }

    /// Closes every open slot. Unknown devices that are connected but not yet
    /// authorized are cut off now.
    async fn close_pairing(&self) -> Result<(), TransportError> {
        let mut inner = self.shared.inner.lock();
        inner.slots.clear();
        for (peer, l) in &inner.links {
            if !inner.allowed.contains(peer) && !l.ready {
                close_conn(&l.conn, CLOSE_NOT_AUTHORIZED, b"pairing closed");
            }
        }
        Ok(())
    }

    async fn prepare_pairing(&self, timeout: Duration) -> bool {
        self.wait_online(timeout).await
    }

    /// Sends the pair request over the connection to the hub, which must have been
    /// added with [`IrohTransport::add_peer`]. Waits up to the connect timeout for
    /// that connection.
    async fn send_pairing(&self, to: DeviceId, slot: &PairingSlot, frame: Vec<u8>) -> Result<(), TransportError> {
        if frame.len() > MAX_FRAME_LEN {
            return Err(TransportError::TooLarge);
        }
        let deadline = tokio::time::Instant::now() + self.shared.config.connect_timeout;
        loop {
            let changed = self.shared.link_changed.notified();
            {
                let inner = self.shared.inner.lock();
                if inner.closed {
                    return Err(TransportError::Closed);
                }
                let Some(d) = inner.dial.get(&to) else {
                    return Err(TransportError::Rejected("unknown hub: add it with add_peer first".into()));
                };
                if let Some(link) = inner.links.get(&to) {
                    return link.out.try_send(Out::Pair { token: slot.token, frame }).map_err(|e| match e {
                        mpsc::error::TrySendError::Full(_) => TransportError::Backpressure,
                        mpsc::error::TrySendError::Closed(_) => TransportError::NotConnected,
                    });
                }
                d.kick.notify_one();
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return Err(TransportError::NotConnected);
            }
        }
    }

    fn pairing_hint(&self) -> Option<String> {
        Some(self.hint().encode())
    }

    async fn close(&self) {
        let was_closed = self.shared.inner.lock().closed;
        self.shutdown_now();
        self.shared.endpoint.close().await;
        if !was_closed {
            let _ = self.shared.events.send(TransportEvent::State(ConnectionState::Closed));
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn hint_round_trip() {
        let hint = P2pHint {
            relay: Some("https://euc1-1.relay.n0.iroh.link./".into()),
            addrs: vec!["192.168.1.20:51820".parse().unwrap(), "[fe80::1]:51820".parse().unwrap()],
        };
        let text = hint.encode();
        assert!(text.starts_with("iroh1;r=https://"));
        assert_eq!(P2pHint::decode(&text), Some(hint));
    }

    #[test]
    fn hint_ignores_unknown_and_bad_fields() {
        let hint = P2pHint::decode("iroh1;x=1;a=not-an-addr;a=10.0.0.2:4000;r=").unwrap();
        assert_eq!(hint.relay, None);
        assert_eq!(hint.addrs, vec!["10.0.0.2:4000".parse::<SocketAddr>().unwrap()]);
        assert_eq!(P2pHint::decode("wss://relay.example"), None);
        assert_eq!(P2pHint::decode("iroh1"), Some(P2pHint::default()));
    }

    #[test]
    fn record_layout() {
        let rec = encode_record(&Out::Frame(vec![9, 8, 7]));
        assert_eq!(rec, [REC_FRAME, 0, 0, 0, 3, 9, 8, 7]);
        let rec = encode_record(&Out::Pair { token: [1; 32], frame: vec![5] });
        assert_eq!(rec.len(), 1 + 32 + 4 + 1);
        assert_eq!(rec.first(), Some(&REC_PAIR));
    }

    #[test]
    fn custom_relays_parse() {
        let cfg = IrohConfig { relays: RelayChoice::Custom(vec!["https://p2p.example.org".into()]), ..IrohConfig::hub() };
        assert!(matches!(cfg.relay_mode(), Ok(RelayMode::Custom(_))));
        let bad = IrohConfig { relays: RelayChoice::Custom(vec!["not a url".into()]), ..IrohConfig::hub() };
        assert!(bad.relay_mode().is_err());
    }
}
