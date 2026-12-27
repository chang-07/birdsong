//! HTTP routes and the per-connection WebSocket loop.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use birdsong_sync::DeviceId;
use birdsong_sync::crypto::{random_bytes, sha256, verify_ed25519};
use birdsong_sync::frame::{FrameHeader, FrameKind};
use birdsong_sync::relay_proto::{self, ClientMsg, RELAY_PROTOCOL, RelayErrorCode, ServerMsg};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::config::Config;
use crate::db::{Db, DbError};
use crate::limits::RateLimiter;
use crate::push::WakeNotifier;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Frames sent per mailbox read.
const DELIVERY_CHUNK: usize = 32;
/// Unacknowledged frames in flight per connection.
const DELIVERY_WINDOW: usize = 64;
const WAKE_EVERY: Duration = Duration::from_secs(60);

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

struct Conn {
    serial: u64,
    wake: mpsc::Sender<()>,
}

pub struct AppState {
    pub config: Config,
    pub db: Db,
    notifier: Arc<dyn WakeNotifier>,
    conns: Mutex<HashMap<DeviceId, Conn>>,
    next_serial: Mutex<u64>,
    ip_limit: RateLimiter<IpAddr>,
    frame_limit: RateLimiter<DeviceId>,
    byte_limit: RateLimiter<DeviceId>,
    wake_limit: RateLimiter<DeviceId>,
}

impl AppState {
    pub fn new(config: Config, db: Db, notifier: Arc<dyn WakeNotifier>) -> Arc<Self> {
        let per_min = f64::from(config.connects_per_minute);
        let fps = f64::from(config.frames_per_second);
        #[allow(clippy::cast_precision_loss)]
        let bps = config.bytes_per_second as f64;
        Arc::new(Self {
            ip_limit: RateLimiter::new(per_min / 60.0, per_min.max(1.0)),
            frame_limit: RateLimiter::new(fps, fps * 10.0),
            byte_limit: RateLimiter::new(bps, bps * 4.0),
            wake_limit: RateLimiter::new(1.0 / WAKE_EVERY.as_secs_f64(), 1.0),
            config,
            db,
            notifier,
            conns: Mutex::new(HashMap::new()),
            next_serial: Mutex::new(0),
        })
    }

    /// Number of devices connected right now.
    pub fn connected(&self) -> usize {
        self.conns.lock().len()
    }

    fn register(&self, id: DeviceId) -> (u64, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel(1);
        let serial = {
            let mut n = self.next_serial.lock();
            *n = n.saturating_add(1);
            *n
        };
        // A newer login replaces the older connection; dropping its sender ends it.
        self.conns.lock().insert(id, Conn { serial, wake: tx });
        (serial, rx)
    }

    fn unregister(&self, id: &DeviceId, serial: u64) {
        let mut conns = self.conns.lock();
        if conns.get(id).is_some_and(|c| c.serial == serial) {
            conns.remove(id);
        }
    }

    /// Tells `id`'s connection that frames wait, or wakes the phone by push.
    async fn notify(&self, id: DeviceId) {
        let online = self.conns.lock().get(&id).map(|c| c.wake.clone());
        if let Some(tx) = online {
            let _ = tx.try_send(());
            return;
        }
        if !self.wake_limit.check(&id, 1.0) {
            return;
        }
        match self.db.push_token(&id) {
            Ok(Some(token)) => {
                if let Err(e) = self.notifier.wake(id, &token).await {
                    tracing::warn!("wake push failed: {e}");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("push token lookup failed: {e}"),
        }
    }

    /// Periodic cleanup: expired frames and slots, idle devices, rate-limit buckets.
    pub fn sweep(&self) {
        let now = now_secs();
        let idle = i64::try_from(self.config.idle_device.as_secs()).unwrap_or(i64::MAX);
        match self.db.sweep(now, now.saturating_sub(idle)) {
            Ok(s) if s.frames + s.slots + s.devices > 0 => {
                tracing::info!("swept {} expired frames, {} slots, {} idle devices", s.frames, s.slots, s.devices);
            }
            Ok(_) => {}
            Err(e) => tracing::error!("sweep failed: {e}"),
        }
        self.ip_limit.prune();
        self.frame_limit.prune();
        self.byte_limit.prune();
        self.wake_limit.prune();
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { "birdsong-relay: end-to-end encrypted store-and-forward. See /healthz.\n" }))
        .route("/healthz", get(health))
        .route(relay_proto::WS_PATH, get(ws_upgrade))
        .with_state(state)
}

async fn health(State(state): State<Arc<AppState>>) -> Response {
    let ok = state.db.queued(&DeviceId([0; 16])).is_ok();
    let body = serde_json::json!({ "status": if ok { "ok" } else { "degraded" }, "protocol": RELAY_PROTOCOL });
    let code = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, axum::Json(body)).into_response()
}

fn client_ip(state: &AppState, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
    if state.config.trust_proxy
        && let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.trim().parse().ok())
    {
        return ip;
    }
    peer.ip()
}

async fn ws_upgrade(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let ip = client_ip(&state, peer, &headers);
    if !state.ip_limit.check(&ip, 1.0) {
        return (StatusCode::TOO_MANY_REQUESTS, "slow down\n").into_response();
    }
    let max = state.config.max_frame_bytes.saturating_add(64 * 1024);
    ws.max_message_size(max).max_frame_size(max).on_upgrade(move |socket| async move {
        Session::run(state, socket).await;
    })
}

fn error(code: RelayErrorCode, message: impl Into<String>, to: Option<DeviceId>) -> ServerMsg {
    ServerMsg::Error { code, message: message.into(), to }
}

async fn send_msg(ws: &mut WebSocket, msg: &ServerMsg) -> Result<(), ()> {
    let text = serde_json::to_string(msg).map_err(|_| ())?;
    ws.send(Message::Text(text.into())).await.map_err(|_| ())
}

struct Session {
    state: Arc<AppState>,
    ws: WebSocket,
    id: DeviceId,
    /// Highest delivery id sent on this connection.
    sent_up_to: u64,
    in_flight: usize,
}

impl Session {
    async fn run(state: Arc<AppState>, mut ws: WebSocket) {
        let Some(id) = login(&state, &mut ws).await else {
            let _ = ws.send(Message::Close(None)).await;
            return;
        };
        let (serial, mut wake) = state.register(id);
        let queued = state.db.queued(&id).unwrap_or(0);
        let mut s = Session { state: state.clone(), ws, id, sent_up_to: 0, in_flight: 0 };
        if send_msg(&mut s.ws, &ServerMsg::Ready { queued }).await.is_ok() {
            s.serve(&mut wake).await;
        }
        state.unregister(&id, serial);
    }

    async fn serve(&mut self, wake: &mut mpsc::Receiver<()>) {
        if self.deliver().await.is_err() {
            return;
        }
        loop {
            tokio::select! {
                msg = tokio::time::timeout(IDLE_TIMEOUT, self.ws.recv()) => {
                    let ok = match msg {
                        Err(_) | Ok(None) | Ok(Some(Err(_))) => return,
                        Ok(Some(Ok(Message::Close(_)))) => return,
                        Ok(Some(Ok(Message::Text(t)))) => self.on_text(t.as_str()).await,
                        Ok(Some(Ok(Message::Binary(b)))) => self.on_frame(&b).await,
                        Ok(Some(Ok(_))) => Ok(()),
                    };
                    if ok.is_err() {
                        return;
                    }
                }
                w = wake.recv() => {
                    if w.is_none() {
                        // Replaced by a newer login of the same device.
                        return;
                    }
                    if self.deliver().await.is_err() {
                        return;
                    }
                }
            }
        }
    }

    /// Sends waiting frames, up to the in-flight window.
    async fn deliver(&mut self) -> Result<(), ()> {
        while self.in_flight < DELIVERY_WINDOW {
            let room = DELIVERY_WINDOW.saturating_sub(self.in_flight).min(DELIVERY_CHUNK);
            let frames = self.state.db.fetch(&self.id, self.sent_up_to, room, now_secs()).map_err(|e| {
                tracing::error!("mailbox read failed: {e}");
            })?;
            if frames.is_empty() {
                return Ok(());
            }
            for (id, frame) in frames {
                self.ws.send(Message::Binary(relay_proto::join_delivery(id, &frame).into())).await.map_err(|_| ())?;
                self.sent_up_to = self.sent_up_to.max(id);
                self.in_flight = self.in_flight.saturating_add(1);
            }
        }
        Ok(())
    }

    async fn reply_error(&mut self, code: RelayErrorCode, message: &str, to: Option<DeviceId>) -> Result<(), ()> {
        send_msg(&mut self.ws, &error(code, message, to)).await
    }

    async fn on_text(&mut self, text: &str) -> Result<(), ()> {
        let Ok(msg) = serde_json::from_str::<ClientMsg>(text) else {
            return self.reply_error(RelayErrorCode::BadRequest, "unreadable message", None).await;
        };
        let now = now_secs();
        match msg {
            ClientMsg::Ack { ids } => {
                if let Err(e) = self.state.db.ack(&self.id, &ids) {
                    tracing::error!("ack failed: {e}");
                }
                self.in_flight = self.in_flight.saturating_sub(ids.len());
                self.deliver().await
            }
            ClientMsg::Grant { peer } => match self.state.db.grant(&self.id, &peer, now) {
                Ok(true) => Ok(()),
                Ok(false) => self.reply_error(RelayErrorCode::NotAuthorized, "no pair request from that device", Some(peer)).await,
                Err(e) => self.internal(e).await,
            },
            ClientMsg::Revoke { peer } => match self.state.db.revoke(&self.id, &peer) {
                Ok(()) => Ok(()),
                Err(e) => self.internal(e).await,
            },
            ClientMsg::PairOpen { token_hash, expires_at } => {
                let expires_at = i64::try_from(expires_at).unwrap_or(i64::MAX);
                match self.state.db.open_slot(&self.id, &token_hash, expires_at, now) {
                    Ok(()) => Ok(()),
                    Err(DbError::TooManySlots) => {
                        self.reply_error(RelayErrorCode::QuotaExceeded, "too many open pairing codes", None).await
                    }
                    Err(e) => self.internal(e).await,
                }
            }
            ClientMsg::PairPost { token, frame } => self.on_pair_post(&token, &frame, now).await,
            ClientMsg::PushToken { token } => {
                let token = token.filter(|t| t.len() <= 256 && t.chars().all(|c| c.is_ascii_alphanumeric()));
                match self.state.db.set_push_token(&self.id, token.as_deref()) {
                    Ok(()) => Ok(()),
                    Err(e) => self.internal(e).await,
                }
            }
            ClientMsg::Ping => send_msg(&mut self.ws, &ServerMsg::Pong).await,
            ClientMsg::Auth { .. } => self.reply_error(RelayErrorCode::BadRequest, "already logged in", None).await,
        }
    }

    async fn internal(&mut self, e: DbError) -> Result<(), ()> {
        tracing::error!("relay storage error: {e}");
        self.reply_error(RelayErrorCode::Internal, "internal error", None).await
    }

    fn rate_ok(&self, bytes: usize) -> bool {
        #[allow(clippy::cast_precision_loss)]
        let cost = bytes as f64;
        self.state.frame_limit.check(&self.id, 1.0) && self.state.byte_limit.check(&self.id, cost)
    }

    async fn on_pair_post(&mut self, token: &[u8; 32], frame: &[u8], now: i64) -> Result<(), ()> {
        if !self.rate_ok(frame.len()) {
            return self.reply_error(RelayErrorCode::RateLimited, "slow down", None).await;
        }
        let header = match FrameHeader::parse(frame) {
            Ok(h) if h.kind == FrameKind::PairRequest && h.sender == self.id => h,
            _ => return self.reply_error(RelayErrorCode::BadRequest, "not a pair request from this device", None).await,
        };
        let owner = match self.state.db.use_slot(&sha256(&[token]), &self.id, now) {
            Ok(Some(o)) if o == header.recipient => o,
            Ok(_) => return self.reply_error(RelayErrorCode::NotAuthorized, "unknown or expired pairing code", None).await,
            Err(e) => return self.internal(e).await,
        };
        self.store(owner, frame, now).await
    }

    async fn on_frame(&mut self, frame: &[u8]) -> Result<(), ()> {
        if frame.len() > self.state.config.max_frame_bytes {
            return self.reply_error(RelayErrorCode::TooLarge, "frame too large", None).await;
        }
        if !self.rate_ok(frame.len()) {
            return self.reply_error(RelayErrorCode::RateLimited, "slow down", None).await;
        }
        let header = match FrameHeader::parse(frame) {
            Ok(h) => h,
            Err(_) => return self.reply_error(RelayErrorCode::BadRequest, "malformed frame", None).await,
        };
        if header.sender != self.id || header.kind == FrameKind::PairRequest {
            return self.reply_error(RelayErrorCode::BadRequest, "frame sender must be this device", None).await;
        }
        match self.state.db.authorized(&self.id, &header.recipient) {
            Ok(true) => {}
            Ok(false) => {
                return self.reply_error(RelayErrorCode::NotAuthorized, "not paired with that device", Some(header.recipient)).await;
            }
            Err(e) => return self.internal(e).await,
        }
        self.store(header.recipient, frame, now_secs()).await
    }

    async fn store(&mut self, recipient: DeviceId, frame: &[u8], now: i64) -> Result<(), ()> {
        let ttl = i64::try_from(self.state.config.frame_ttl.as_secs()).unwrap_or(i64::MAX);
        let cfg = &self.state.config;
        match self.state.db.enqueue(&recipient, &self.id, frame, now.saturating_add(ttl), cfg.mailbox_max_bytes, cfg.mailbox_max_frames) {
            Ok(_) => {
                self.state.notify(recipient).await;
                Ok(())
            }
            Err(DbError::Quota) => self.reply_error(RelayErrorCode::QuotaExceeded, "recipient's mailbox is full", Some(recipient)).await,
            Err(e) => self.internal(e).await,
        }
    }
}

/// Challenge-response login. Returns the authenticated device id.
async fn login(state: &AppState, ws: &mut WebSocket) -> Option<DeviceId> {
    let nonce: [u8; 32] = random_bytes().ok()?;
    send_msg(ws, &ServerMsg::Challenge { proto: RELAY_PROTOCOL, nonce: nonce.to_vec() }).await.ok()?;
    let msg = tokio::time::timeout(LOGIN_TIMEOUT, ws.recv()).await.ok()??.ok()?;
    let Message::Text(text) = msg else { return None };
    let fail = |m: &'static str| error(RelayErrorCode::AuthFailed, m, None);
    let Ok(ClientMsg::Auth { proto, device, public_key, signature }) = serde_json::from_str::<ClientMsg>(text.as_str())
    else {
        let _ = send_msg(ws, &fail("expected auth")).await;
        return None;
    };
    if proto != RELAY_PROTOCOL {
        let _ = send_msg(ws, &error(RelayErrorCode::UnsupportedVersion, "unsupported relay protocol", None)).await;
        return None;
    }
    if DeviceId::from_sign_key(&public_key) != device {
        let _ = send_msg(ws, &fail("device id does not match key")).await;
        return None;
    }
    if verify_ed25519(&public_key, &relay_proto::auth_message(&nonce, &device), &signature).is_err() {
        let _ = send_msg(ws, &fail("bad signature")).await;
        return None;
    }
    match state.db.login(&device, &public_key, now_secs()) {
        Ok(()) => Some(device),
        Err(e) => {
            tracing::warn!("login refused: {e}");
            let _ = send_msg(ws, &fail("login refused")).await;
            None
        }
    }
}
