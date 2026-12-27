//! The relay client: a WebSocket (over TLS for `wss://`) to `birdsong-relay`.
//!
//! A background task keeps the connection up: it logs in by signing the relay's
//! challenge, delivers inbound frames, acknowledges them, and reconnects with
//! exponential backoff. Frames and control requests sent while disconnected wait in
//! a bounded queue and go out after the next login.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use super::{ConnectionState, Inbound, Transport, TransportError, TransportEvent};
use crate::crypto::{DeviceId, Identity};
use crate::frame::{FrameHeader, MAX_FRAME_LEN};
use crate::pairing::PairingSlot;
use crate::relay_proto::{self, ClientMsg, RELAY_PROTOCOL, ServerMsg};

/// The relay the Birdsong project runs. Users can point at their own.
pub const DEFAULT_RELAY_URL: &str = "wss://relay.trybirdsong.org";

#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// `wss://host[:port]` (or `ws://` for local tests). The path `/v1/ws` is added.
    pub url: String,
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
    /// Frames and control requests that may wait while disconnected.
    pub queue: usize,
    /// No message from the relay for this long means the connection is dead.
    pub idle_timeout: Duration,
}

impl RelayConfig {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            reconnect_min: Duration::from_millis(250),
            reconnect_max: Duration::from_secs(60),
            queue: 512,
            idle_timeout: Duration::from_secs(90),
        }
    }

    fn ws_url(&self) -> String {
        let base = self.url.trim_end_matches('/');
        if base.ends_with(relay_proto::WS_PATH) { base.to_string() } else { format!("{base}{}", relay_proto::WS_PATH) }
    }
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self::new(DEFAULT_RELAY_URL)
    }
}

enum Outgoing {
    Frame(Vec<u8>),
    Control(ClientMsg),
}

pub struct RelayTransport {
    id: DeviceId,
    out: mpsc::Sender<Outgoing>,
    inbound: AsyncMutex<mpsc::Receiver<Inbound>>,
    events: broadcast::Sender<TransportEvent>,
    state: Arc<Mutex<ConnectionState>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl RelayTransport {
    /// Starts the connection task. Must be called inside a Tokio runtime.
    pub fn start(identity: &Identity, config: RelayConfig) -> Self {
        let (out_tx, out_rx) = mpsc::channel(config.queue.max(1));
        let (in_tx, in_rx) = mpsc::channel(256);
        let (events, _) = broadcast::channel(64);
        let state = Arc::new(Mutex::new(ConnectionState::Connecting));
        let worker = Worker {
            identity: identity.clone(),
            config,
            out: out_rx,
            inbound: in_tx,
            events: events.clone(),
            state: state.clone(),
        };
        let task = tokio::spawn(worker.run());
        Self {
            id: identity.device_id(),
            out: out_tx,
            inbound: AsyncMutex::new(in_rx),
            events,
            state,
            task: Mutex::new(Some(task)),
        }
    }

    fn queue(&self, item: Outgoing) -> Result<(), TransportError> {
        if *self.state.lock() == ConnectionState::Closed {
            return Err(TransportError::Closed);
        }
        self.out.try_send(item).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => TransportError::Backpressure,
            mpsc::error::TrySendError::Closed(_) => TransportError::Closed,
        })
    }
}

impl Drop for RelayTransport {
    fn drop(&mut self) {
        if let Some(t) = self.task.lock().take() {
            t.abort();
        }
    }
}

#[async_trait]
impl Transport for RelayTransport {
    fn local_id(&self) -> DeviceId {
        self.id
    }

    fn peer_mode(&self, _peer: DeviceId) -> Option<super::TransportMode> {
        Some(super::TransportMode::Relay)
    }

    async fn send(&self, to: DeviceId, frame: Vec<u8>) -> Result<(), TransportError> {
        if frame.len() > MAX_FRAME_LEN {
            return Err(TransportError::TooLarge);
        }
        let _ = to; // the relay reads the recipient from the frame header
        self.queue(Outgoing::Frame(frame))
    }

    async fn recv(&self) -> Option<Inbound> {
        self.inbound.lock().await.recv().await
    }

    fn subscribe(&self) -> broadcast::Receiver<TransportEvent> {
        self.events.subscribe()
    }

    fn state(&self) -> ConnectionState {
        *self.state.lock()
    }

    async fn authorize_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        self.queue(Outgoing::Control(ClientMsg::Grant { peer }))
    }

    async fn revoke_peer(&self, peer: DeviceId) -> Result<(), TransportError> {
        self.queue(Outgoing::Control(ClientMsg::Revoke { peer }))
    }

    async fn open_pairing(&self, slot: &PairingSlot) -> Result<(), TransportError> {
        self.queue(Outgoing::Control(ClientMsg::PairOpen { token_hash: slot.token_hash(), expires_at: slot.expires_at }))
    }

    async fn send_pairing(&self, _to: DeviceId, slot: &PairingSlot, frame: Vec<u8>) -> Result<(), TransportError> {
        self.queue(Outgoing::Control(ClientMsg::PairPost { token: slot.token, frame }))
    }

    async fn register_push_token(&self, token: &str) -> Result<(), TransportError> {
        self.queue(Outgoing::Control(ClientMsg::PushToken { token: Some(token.to_string()) }))
    }

    async fn close(&self) {
        *self.state.lock() = ConnectionState::Closed;
        if let Some(t) = self.task.lock().take() {
            t.abort();
        }
        let _ = self.events.send(TransportEvent::State(ConnectionState::Closed));
    }
}

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct Worker {
    identity: Identity,
    config: RelayConfig,
    out: mpsc::Receiver<Outgoing>,
    inbound: mpsc::Sender<Inbound>,
    events: broadcast::Sender<TransportEvent>,
    state: Arc<Mutex<ConnectionState>>,
}

enum End {
    /// The relay refused the login; retry slowly.
    AuthFailed,
    Lost,
    /// The transport was dropped.
    Stop,
}

impl Worker {
    fn set_state(&self, s: ConnectionState) {
        let mut cur = self.state.lock();
        if *cur == ConnectionState::Closed || *cur == s {
            return;
        }
        *cur = s;
        drop(cur);
        let _ = self.events.send(TransportEvent::State(s));
    }

    async fn run(mut self) {
        let mut backoff = self.config.reconnect_min;
        loop {
            self.set_state(ConnectionState::Connecting);
            let end = match self.connect().await {
                Ok(ws) => {
                    backoff = self.config.reconnect_min;
                    self.session(ws).await
                }
                Err(e) => {
                    tracing::debug!("relay connect failed: {e}");
                    End::Lost
                }
            };
            match end {
                End::Stop => return,
                End::AuthFailed => backoff = self.config.reconnect_max,
                End::Lost => {}
            }
            self.set_state(ConnectionState::Disconnected);
            tokio::time::sleep(jitter(backoff)).await;
            backoff = backoff.saturating_mul(2).min(self.config.reconnect_max);
        }
    }

    async fn connect(&self) -> Result<Ws, String> {
        let url = self.config.ws_url();
        let connector = if url.starts_with("wss://") { Some(Connector::Rustls(tls_config()?)) } else { None };
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(20),
            tokio_tungstenite::connect_async_tls_with_config(url.as_str(), None, true, connector),
        )
        .await
        .map_err(|_| "connect timed out".to_string())?
        .map_err(|e| e.to_string())?;
        Ok(ws)
    }

    async fn login(&self, ws: &mut Ws) -> Result<(), End> {
        let first = tokio::time::timeout(Duration::from_secs(20), ws.next()).await.map_err(|_| End::Lost)?;
        let Some(Ok(Message::Text(text))) = first else { return Err(End::Lost) };
        let Ok(ServerMsg::Challenge { proto, nonce }) = serde_json::from_str::<ServerMsg>(text.as_str()) else {
            return Err(End::Lost);
        };
        if proto != RELAY_PROTOCOL {
            tracing::warn!("relay speaks protocol {proto}, this build {RELAY_PROTOCOL}");
            return Err(End::AuthFailed);
        }
        let device = self.identity.device_id();
        let auth = ClientMsg::Auth {
            proto: RELAY_PROTOCOL,
            device,
            public_key: self.identity.public().sign,
            signature: self.identity.sign(&relay_proto::auth_message(&nonce, &device)).to_vec(),
        };
        send_json(ws, &auth).await.map_err(|_| End::Lost)?;
        let reply = tokio::time::timeout(Duration::from_secs(20), ws.next()).await.map_err(|_| End::Lost)?;
        match reply {
            Some(Ok(Message::Text(text))) => match serde_json::from_str::<ServerMsg>(text.as_str()) {
                Ok(ServerMsg::Ready { .. }) => Ok(()),
                Ok(ServerMsg::Error { message, .. }) => {
                    tracing::warn!("relay refused login: {message}");
                    Err(End::AuthFailed)
                }
                _ => Err(End::Lost),
            },
            _ => Err(End::Lost),
        }
    }

    async fn session(&mut self, mut ws: Ws) -> End {
        if let Err(end) = self.login(&mut ws).await {
            return end;
        }
        self.set_state(ConnectionState::Connected);
        let mut ping = tokio::time::interval(Duration::from_secs(30));
        ping.tick().await;
        let mut last_heard = tokio::time::Instant::now();
        loop {
            tokio::select! {
                msg = ws.next() => {
                    last_heard = tokio::time::Instant::now();
                    match msg {
                        Some(Ok(Message::Binary(b))) => {
                            let Some((id, frame)) = relay_proto::split_delivery(&b) else { continue };
                            let from = match FrameHeader::parse(frame) {
                                Ok(h) => h.sender,
                                Err(_) => {
                                    // Not a frame we can route; ack it so it does not come back.
                                    let _ = send_json(&mut ws, &ClientMsg::Ack { ids: vec![id] }).await;
                                    continue;
                                }
                            };
                            if self.inbound.send(Inbound { from, frame: frame.to_vec() }).await.is_err() {
                                return End::Stop;
                            }
                            if send_json(&mut ws, &ClientMsg::Ack { ids: vec![id] }).await.is_err() {
                                return End::Lost;
                            }
                        }
                        Some(Ok(Message::Text(t))) => {
                            if let Ok(ServerMsg::Error { message, to, .. }) = serde_json::from_str::<ServerMsg>(t.as_str()) {
                                let _ = self.events.send(TransportEvent::Rejected { to, reason: message });
                            }
                        }
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return End::Lost,
                        Some(Ok(_)) => {}
                    }
                }
                item = self.out.recv() => {
                    let sent = match item {
                        None => return End::Stop,
                        Some(Outgoing::Frame(frame)) => ws.send(Message::Binary(frame.into())).await.map_err(|e| e.to_string()),
                        Some(Outgoing::Control(msg)) => send_json(&mut ws, &msg).await,
                    };
                    if sent.is_err() {
                        return End::Lost;
                    }
                }
                _ = ping.tick() => {
                    if last_heard.elapsed() > self.config.idle_timeout {
                        return End::Lost;
                    }
                    if send_json(&mut ws, &ClientMsg::Ping).await.is_err() {
                        return End::Lost;
                    }
                }
            }
        }
    }
}

async fn send_json(ws: &mut Ws, msg: &ClientMsg) -> Result<(), String> {
    let text = serde_json::to_string(msg).map_err(|e| e.to_string())?;
    ws.send(Message::Text(text.into())).await.map_err(|e| e.to_string())
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Up to 25% random jitter so many phones do not reconnect in lockstep.
fn jitter(d: Duration) -> Duration {
    let r: [u8; 2] = crate::crypto::random_bytes().unwrap_or([0, 0]);
    let frac = f64::from(u16::from_be_bytes(r)) / f64::from(u16::MAX) * 0.25;
    d.mul_f64(1.0 + frac)
}
