//! HTTP routes and the per-connection WebSocket loop.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use birdsong_sync::DeviceId;
use birdsong_sync::crypto::{random_bytes, sha256, verify_ed25519};
use birdsong_sync::frame::{FrameHeader, FrameKind};
use birdsong_sync::relay_proto::{self, ClientMsg, RELAY_PROTOCOL, RelayErrorCode, ServerMsg};
use parking_lot::Mutex;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::Instant;

use crate::config::Config;
use crate::db::{Db, DbError};
use crate::limits::RateLimiter;
use crate::metrics::{Gauges, Metrics};
use crate::push::{Coalescer, Decision, WakeError, WakeNotifier};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Frames sent per mailbox read.
const DELIVERY_CHUNK: usize = 32;
/// Unacknowledged frames in flight per connection.
const DELIVERY_WINDOW: usize = 64;
/// Wake requests waiting for the push dispatcher; more are dropped.
const WAKE_QUEUE: usize = 8192;
/// Pushes in flight to the push service at once.
const WAKE_CONCURRENCY: usize = 64;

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

enum WakeMsg {
    /// A frame was stored for this offline device.
    Frame(DeviceId),
    /// The device connected: cancel its trailing push.
    Online(DeviceId),
}

pub struct AppState {
    pub config: Config,
    pub db: Db,
    pub metrics: Metrics,
    notifier: Arc<dyn WakeNotifier>,
    conns: Mutex<HashMap<DeviceId, Conn>>,
    next_serial: Mutex<u64>,
    ip_limit: RateLimiter<IpAddr>,
    registration_limit: RateLimiter<IpAddr>,
    frame_limit: RateLimiter<DeviceId>,
    byte_limit: RateLimiter<DeviceId>,
    wake_tx: mpsc::Sender<WakeMsg>,
    wake_slots: Arc<Semaphore>,
    /// Open device sessions, in total and per IP address.
    sessions: AtomicUsize,
    sessions_per_ip: Mutex<HashMap<IpAddr, usize>>,
    /// TCP connections not yet upgraded (maintained by the accept loop).
    pub(crate) pending: AtomicUsize,
    shutdown: watch::Sender<bool>,
}

impl AppState {
    /// Builds the state and starts the push dispatcher (needs a Tokio runtime; without
    /// one, wake pushes are off).
    pub fn new(config: Config, db: Db, notifier: Arc<dyn WakeNotifier>) -> Arc<Self> {
        let per_min = f64::from(config.connects_per_minute);
        let per_hour = f64::from(config.registrations_per_hour);
        let fps = f64::from(config.frames_per_second);
        #[allow(clippy::cast_precision_loss)]
        let bps = config.bytes_per_second as f64;
        let (wake_tx, wake_rx) = mpsc::channel(WAKE_QUEUE);
        let interval = config.wake_interval;
        Arc::new_cyclic(|weak| {
            match tokio::runtime::Handle::try_current() {
                Ok(rt) => {
                    rt.spawn(wake_loop(weak.clone(), wake_rx, interval));
                }
                Err(_) => tracing::warn!("no async runtime: wake pushes are off"),
            }
            Self {
                ip_limit: RateLimiter::new(per_min / 60.0, per_min.max(1.0)),
                registration_limit: RateLimiter::new(per_hour / 3600.0, per_hour.max(1.0)),
                frame_limit: RateLimiter::new(fps, fps * 10.0),
                byte_limit: RateLimiter::new(bps, bps * 4.0),
                config,
                db,
                metrics: Metrics::default(),
                notifier,
                conns: Mutex::new(HashMap::new()),
                next_serial: Mutex::new(0),
                wake_tx,
                wake_slots: Arc::new(Semaphore::new(WAKE_CONCURRENCY)),
                sessions: AtomicUsize::new(0),
                sessions_per_ip: Mutex::new(HashMap::new()),
                pending: AtomicUsize::new(0),
                shutdown: watch::channel(false).0,
            }
        })
    }

    /// Number of devices connected right now.
    pub fn connected(&self) -> usize {
        self.conns.lock().len()
    }

    fn is_online(&self, id: &DeviceId) -> bool {
        self.conns.lock().contains_key(id)
    }

    /// Asks every device session to close (graceful shutdown).
    pub fn close_sessions(&self) {
        let _ = self.shutdown.send(true);
    }

    /// Open device sessions (logged in or still logging in).
    pub fn sessions(&self) -> usize {
        self.sessions.load(Ordering::Relaxed)
    }

    /// Takes a session slot for `ip`, or `None` when a cap is reached.
    fn try_session(self: &Arc<Self>, ip: IpAddr) -> Option<SessionGuard> {
        let mut per_ip = self.sessions_per_ip.lock();
        let n = per_ip.entry(ip).or_insert(0);
        if *n >= self.config.max_connections_per_ip || self.sessions.load(Ordering::Relaxed) >= self.config.max_connections {
            if *n == 0 {
                per_ip.remove(&ip);
            }
            return None;
        }
        *n += 1;
        self.sessions.fetch_add(1, Ordering::Relaxed);
        Some(SessionGuard { state: self.clone(), ip })
    }

    pub fn render_metrics(&self) -> String {
        let (mailbox_frames, mailbox_bytes) = self.db.totals();
        let g = Gauges {
            sessions: self.sessions() as u64,
            pending: self.pending.load(Ordering::Relaxed) as u64,
            mailbox_frames,
            mailbox_bytes,
            devices: self.db.device_count().unwrap_or(0),
        };
        self.metrics.render(&g)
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
        let _ = self.wake_tx.try_send(WakeMsg::Online(id));
        (serial, rx)
    }

    fn unregister(&self, id: &DeviceId, serial: u64) {
        let mut conns = self.conns.lock();
        if conns.get(id).is_some_and(|c| c.serial == serial) {
            conns.remove(id);
        }
    }

    /// Tells `id`'s connection that frames wait, or queues a wake push. Never waits
    /// on the push service.
    fn notify(&self, id: DeviceId) {
        let online = self.conns.lock().get(&id).map(|c| c.wake.clone());
        if let Some(tx) = online {
            let _ = tx.try_send(());
            return;
        }
        if self.wake_tx.try_send(WakeMsg::Frame(id)).is_err() {
            Metrics::inc(&self.metrics.pushes_failed_total);
        }
    }

    /// Sends one wake push to `id` if it is still offline, frames still wait and it
    /// has a token. Runs on its own task.
    fn fire_wake(self: Arc<Self>, id: DeviceId) {
        if self.is_online(&id) {
            return;
        }
        match self.db.queued(&id) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("mailbox count failed: {e}");
                return;
            }
        }
        let token = match self.db.push_token(&id) {
            Ok(Some(t)) => t,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("push token lookup failed: {e}");
                return;
            }
        };
        let Ok(permit) = self.wake_slots.clone().try_acquire_owned() else {
            Metrics::inc(&self.metrics.pushes_failed_total);
            tracing::warn!("too many wake pushes in flight; one skipped");
            return;
        };
        tokio::spawn(async move {
            let _permit = permit;
            match self.notifier.wake(id, &token).await {
                Ok(()) => Metrics::inc(&self.metrics.pushes_sent_total),
                Err(WakeError::Unregistered) => {
                    Metrics::inc(&self.metrics.push_tokens_dropped_total);
                    if let Err(e) = self.db.drop_push_token(&id, &token) {
                        tracing::warn!("could not drop a push token: {e}");
                    }
                }
                Err(WakeError::Failed(m)) => {
                    Metrics::inc(&self.metrics.pushes_failed_total);
                    tracing::warn!("wake push failed: {m}");
                }
            }
        });
    }

    /// Periodic cleanup: expired frames and slots, idle devices, rate-limit buckets.
    pub fn sweep(&self) {
        let now = now_secs();
        let idle = i64::try_from(self.config.idle_device.as_secs()).unwrap_or(i64::MAX);
        match self.db.sweep(now, now.saturating_sub(idle)) {
            Ok(s) if s.frames + s.slots + s.devices > 0 => {
                Metrics::add(&self.metrics.swept_frames_total, s.frames as u64);
                tracing::info!("swept {} expired frames, {} slots, {} idle devices", s.frames, s.slots, s.devices);
            }
            Ok(_) => {}
            Err(e) => tracing::error!("sweep failed: {e}"),
        }
        self.ip_limit.prune();
        self.frame_limit.prune();
        self.byte_limit.prune();
        self.registration_limit.prune();
    }
}

/// Releases a session slot when the session ends.
struct SessionGuard {
    state: Arc<AppState>,
    ip: IpAddr,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.state.sessions.fetch_sub(1, Ordering::Relaxed);
        let mut per_ip = self.state.sessions_per_ip.lock();
        if let Some(n) = per_ip.get_mut(&self.ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                per_ip.remove(&self.ip);
            }
        }
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// The push dispatcher: coalesces wake requests per device and fires pushes.
async fn wake_loop(weak: Weak<AppState>, mut rx: mpsc::Receiver<WakeMsg>, interval: Duration) {
    let mut coalescer = Coalescer::new(interval);
    let mut timers: BinaryHeap<Reverse<(Instant, [u8; 16])>> = BinaryHeap::new();
    let mut prune = tokio::time::interval(Duration::from_secs(60));
    let fire = |id: DeviceId| {
        if let Some(state) = weak.upgrade() {
            state.fire_wake(id);
        }
    };
    let coalesced = || {
        if let Some(state) = weak.upgrade() {
            Metrics::inc(&state.metrics.pushes_coalesced_total);
        }
    };
    loop {
        let next = timers.peek().map(|Reverse((t, _))| *t);
        tokio::select! {
            msg = rx.recv() => match msg {
                None => return,
                Some(WakeMsg::Online(id)) => coalescer.forget(&id),
                Some(WakeMsg::Frame(id)) => match coalescer.request(id, Instant::now()) {
                    Decision::SendNow => fire(id),
                    Decision::Later(at) => {
                        timers.push(Reverse((at, id.0)));
                        coalesced();
                    }
                    Decision::Folded => coalesced(),
                },
            },
            () = sleep_until(next) => {
                if let Some(Reverse((_, raw))) = timers.pop() {
                    let id = DeviceId(raw);
                    if coalescer.due(id, Instant::now()) {
                        fire(id);
                    }
                }
            }
            _ = prune.tick() => coalescer.prune(Instant::now()),
        }
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { "birdsong-relay: end-to-end encrypted store-and-forward. See /healthz.\n" }))
        .route("/healthz", get(health))
        .route("/metrics", get(metrics_public))
        .route(relay_proto::WS_PATH, get(ws_upgrade))
        .with_state(state)
}

/// The private metrics listener's router (`BIRDSONG_RELAY_METRICS_LISTEN`): `/metrics`
/// without a token. Bind it only to a private network.
pub fn metrics_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/metrics", get(|State(state): State<Arc<AppState>>| async move { metrics_response(&state) }))
        .with_state(state)
}

fn metrics_response(state: &AppState) -> Response {
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], state.render_metrics()).into_response()
}

/// Compares through SHA-256 so the time taken does not depend on where they differ.
fn token_matches(given: &str, expected: &str) -> bool {
    let (a, b) = (sha256(&[given.as_bytes()]), sha256(&[expected.as_bytes()]));
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn metrics_public(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(expected) = state.config.metrics_token.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .unwrap_or("");
    if given.is_empty() || !token_matches(given, expected.expose()) {
        return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Bearer")], "unauthorized\n").into_response();
    }
    metrics_response(&state)
}

async fn health(State(state): State<Arc<AppState>>) -> Response {
    let ok = state.db.queued(&DeviceId([0; 16])).is_ok();
    let body = serde_json::json!({ "status": if ok { "ok" } else { "degraded" }, "protocol": RELAY_PROTOCOL });
    let code = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, axum::Json(body)).into_response()
}

fn client_ip(config: &Config, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
    // The last entry is the one our proxy added; earlier ones come from the client.
    if config.trust_proxy
        && let Some(ip) = headers
            .get_all(config.client_ip_header.as_str())
            .iter()
            .next_back()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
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
    let ip = client_ip(&state.config, peer, &headers);
    if !state.ip_limit.check(&ip, 1.0) {
        Metrics::inc(&state.metrics.connections_refused_total);
        return (StatusCode::TOO_MANY_REQUESTS, "slow down\n").into_response();
    }
    let Some(guard) = state.try_session(ip) else {
        Metrics::inc(&state.metrics.connections_refused_total);
        return (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "30")], "too many connections\n").into_response();
    };
    Metrics::inc(&state.metrics.connections_total);
    let max = state.config.max_frame_bytes.saturating_add(64 * 1024);
    ws.max_message_size(max).max_frame_size(max).on_upgrade(move |socket| async move {
        Session::run(state, socket, ip, guard).await;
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
    async fn run(state: Arc<AppState>, mut ws: WebSocket, ip: IpAddr, _guard: SessionGuard) {
        let Some(id) = login(&state, &mut ws, ip).await else {
            Metrics::inc(&state.metrics.login_failures_total);
            let _ = ws.send(Message::Close(None)).await;
            return;
        };
        Metrics::inc(&state.metrics.logins_total);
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
        let mut shutdown = self.state.shutdown.subscribe();
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    let _ = self.ws.send(Message::Close(None)).await;
                    return;
                }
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
                Metrics::inc(&self.state.metrics.frames_out_total);
            }
        }
        Ok(())
    }

    async fn reply_error(&mut self, code: RelayErrorCode, message: &str, to: Option<DeviceId>) -> Result<(), ()> {
        let m = &self.state.metrics;
        match code {
            RelayErrorCode::RateLimited => Metrics::inc(&m.rejected_rate_limited_total),
            RelayErrorCode::NotAuthorized => Metrics::inc(&m.rejected_unauthorized_total),
            RelayErrorCode::TooLarge => Metrics::inc(&m.rejected_too_large_total),
            RelayErrorCode::BadRequest => Metrics::inc(&m.rejected_bad_request_total),
            _ => {}
        }
        send_msg(&mut self.ws, &error(code, message, to)).await
    }

    async fn on_text(&mut self, text: &str) -> Result<(), ()> {
        let Ok(msg) = serde_json::from_str::<ClientMsg>(text) else {
            return self.reply_error(RelayErrorCode::BadRequest, "unreadable message", None).await;
        };
        let now = now_secs();
        match msg {
            ClientMsg::Ack { ids } => {
                if ids.len() > DELIVERY_WINDOW * 4 {
                    return self.reply_error(RelayErrorCode::BadRequest, "too many ids in one ack", None).await;
                }
                Metrics::add(&self.state.metrics.frames_acked_total, ids.len() as u64);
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
        match self.state.db.enqueue_capped(
            &recipient,
            &self.id,
            frame,
            now.saturating_add(ttl),
            cfg.mailbox_max_bytes,
            cfg.mailbox_max_frames,
            cfg.store_max_bytes,
        ) {
            Ok(_) => {
                Metrics::inc(&self.state.metrics.frames_in_total);
                Metrics::add(&self.state.metrics.frame_bytes_in_total, frame.len() as u64);
                self.state.notify(recipient);
                Ok(())
            }
            Err(DbError::Quota) => {
                Metrics::inc(&self.state.metrics.rejected_quota_total);
                self.reply_error(RelayErrorCode::QuotaExceeded, "recipient's mailbox is full", Some(recipient)).await
            }
            Err(DbError::StoreFull) => {
                Metrics::inc(&self.state.metrics.rejected_store_full_total);
                tracing::warn!("store limit reached: refusing frames");
                self.reply_error(RelayErrorCode::QuotaExceeded, "relay storage is full; try later", Some(recipient)).await
            }
            Err(e) => self.internal(e).await,
        }
    }
}

/// Challenge-response login. Returns the authenticated device id.
async fn login(state: &AppState, ws: &mut WebSocket, ip: IpAddr) -> Option<DeviceId> {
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
    match state.db.is_known(&device) {
        Ok(true) => {}
        Ok(false) => {
            if !state.registration_limit.check(&ip, 1.0) {
                Metrics::inc(&state.metrics.registrations_refused_total);
                let _ = send_msg(ws, &error(RelayErrorCode::RateLimited, "too many new devices from this address", None)).await;
                return None;
            }
            Metrics::inc(&state.metrics.registrations_total);
        }
        Err(e) => {
            tracing::warn!("device lookup failed: {e}");
            let _ = send_msg(ws, &fail("login refused")).await;
            return None;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn client_ip_uses_the_proxys_entry() {
        let peer: SocketAddr = "10.0.0.1:5000".parse().unwrap_or_else(|_| unreachable!());
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "6.6.6.6, 203.0.113.7".parse().unwrap_or_else(|_| unreachable!()));
        h.insert("fly-client-ip", "198.51.100.9".parse().unwrap_or_else(|_| unreachable!()));
        let off = Config::default();
        assert_eq!(client_ip(&off, peer, &h).to_string(), "10.0.0.1", "headers ignored unless trusted");
        let on = Config { trust_proxy: true, ..Config::default() };
        assert_eq!(client_ip(&on, peer, &h).to_string(), "203.0.113.7", "not the client-supplied 6.6.6.6");
        let fly = Config { trust_proxy: true, client_ip_header: "fly-client-ip".into(), ..Config::default() };
        assert_eq!(client_ip(&fly, peer, &h).to_string(), "198.51.100.9");
        assert_eq!(client_ip(&on, peer, &HeaderMap::new()).to_string(), "10.0.0.1");
    }

    #[test]
    fn metrics_token_compare() {
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abd", "abc"));
        assert!(!token_matches("", "abc"));
    }
}
