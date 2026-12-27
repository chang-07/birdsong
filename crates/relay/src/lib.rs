//! `birdsong-relay`: a small store-and-forward server for Birdsong device sync.
//!
//! Devices log in by signing a challenge with their Ed25519 key, then exchange
//! sealed frames (see `birdsong_sync::frame`) through per-device mailboxes. The relay
//! sees device ids, frame sizes (padded) and timing; it never sees keys or content.
//! See `docs/relay.md`.

pub mod apns;
pub mod config;
pub mod db;
pub mod limits;
pub mod metrics;
pub mod push;
pub mod server;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

pub use config::Config;
pub use server::{AppState, metrics_router, router};

/// Builds the shared state: opens the database and plugs in the wake notifier.
pub fn build_state(config: Config, notifier: Arc<dyn push::WakeNotifier>) -> anyhow::Result<Arc<AppState>> {
    let db = db::Db::open(&config.db_path)?;
    Ok(AppState::new(config, db, notifier))
}

/// The notifier the environment asks for: APNs when a key is configured, else none.
pub fn notifier_from_env() -> anyhow::Result<Arc<dyn push::WakeNotifier>> {
    match apns::ApnsConfig::from_env()? {
        Some(cfg) => {
            let sandbox = cfg.base_url == apns::SANDBOX_URL;
            let n = apns::ApnsNotifier::from_config(&cfg)?;
            tracing::info!("wake pushes: APNs{} for topic {}", if sandbox { " (sandbox)" } else { "" }, cfg.topic);
            Ok(Arc::new(n))
        }
        None => {
            tracing::info!("wake pushes: off (no APNs key configured)");
            Ok(Arc::new(push::NoopNotifier))
        }
    }
}

/// Spawns the periodic sweeper. It stops when `state` has no other owners.
pub fn spawn_sweeper(state: &Arc<AppState>) -> tokio::task::JoinHandle<()> {
    let weak = Arc::downgrade(state);
    let every = state.config.sweep_every;
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        loop {
            tick.tick().await;
            let Some(state) = weak.upgrade() else { return };
            state.sweep();
        }
    })
}

/// Loads a PEM certificate chain and key into a TLS acceptor (HTTP/1.1 only).
pub fn tls_acceptor(cert: &std::path::Path, key: &std::path::Path) -> anyhow::Result<TlsAcceptor> {
    use rustls_pki_types::pem::PemObject;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};
    let certs = CertificateDer::pem_file_iter(cert)
        .map_err(|e| anyhow::anyhow!("TLS certificate {}: {e}", cert.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| anyhow::anyhow!("TLS certificate {}: {e}", cert.display()))?;
    let key = PrivateKeyDer::from_pem_file(key).map_err(|_| anyhow::anyhow!("TLS key {} is not a PEM key", key.display()))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

/// Decrements the pending-connection gauge when a connection stops being pending.
struct Pending(Arc<AppState>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.pending.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Serves `app` on `listener` until `shutdown` resolves, then asks sessions to close
/// and waits up to `drain` for them.
///
/// Guards: at most `max_pending` connections may be in the TLS handshake or the
/// HTTP request head at once; the handshake and the request head each have a time
/// limit (slow-loris); request heads are capped at 16 KiB.
pub async fn serve_with(
    state: Arc<AppState>,
    app: Router,
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    shutdown: impl Future<Output = ()>,
    drain: Duration,
) -> std::io::Result<()> {
    let mut shutdown = std::pin::pin!(shutdown);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    loop {
        let (tcp, peer) = tokio::select! {
            () = &mut shutdown => break,
            r = listener.accept() => match r {
                Ok(c) => c,
                Err(e) => {
                    // EMFILE and friends: back off instead of spinning.
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        if state.pending.load(Ordering::Relaxed) >= state.config.max_pending {
            metrics::Metrics::inc(&state.metrics.pending_refused_total);
            drop(tcp);
            continue;
        }
        state.pending.fetch_add(1, Ordering::Relaxed);
        let pending = Pending(state.clone());
        let _ = tcp.set_nodelay(true);
        let app = app.clone();
        let tls = tls.clone();
        let cfg = state.config.clone();
        let mut stop = stop_rx.clone();
        tokio::spawn(async move {
            // The connection counts as pending until hyper is done with it: idle
            // keep-alive connections also hit the header timeout. An upgraded
            // WebSocket leaves hyper and counts as a session instead.
            let result = match tls {
                None => serve_connection(TokioIo::new(tcp), peer, app, &cfg, &mut stop).await,
                Some(acceptor) => match tokio::time::timeout(cfg.tls_handshake_timeout, acceptor.accept(tcp)).await {
                    Ok(Ok(stream)) => serve_connection(TokioIo::new(stream), peer, app, &cfg, &mut stop).await,
                    _ => return,
                },
            };
            drop(pending);
            if let Err(e) = result {
                tracing::debug!("connection ended: {e}");
            }
        });
    }
    let _ = stop_tx.send(true);
    state.close_sessions();
    let deadline = tokio::time::Instant::now() + drain;
    while state.sessions() > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

/// One HTTP/1.1 connection, with upgrades (WebSocket) and graceful shutdown.
async fn serve_connection<I>(
    io: I,
    peer: SocketAddr,
    app: Router,
    cfg: &Config,
    stop: &mut tokio::sync::watch::Receiver<bool>,
) -> hyper::Result<()>
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let svc = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
        req.extensions_mut().insert(ConnectInfo(peer));
        let mut app = app.clone();
        async move { tower_service::Service::call(&mut app, req).await }
    });
    let mut http = hyper::server::conn::http1::Builder::new();
    http.timer(TokioTimer::new()).header_read_timeout(cfg.header_timeout).max_buf_size(16 * 1024).keep_alive(true);
    let conn = http.serve_connection(io, svc).with_upgrades();
    let mut conn = std::pin::pin!(conn);
    tokio::select! {
        r = conn.as_mut() => r,
        _ = stop.changed() => {
            conn.as_mut().graceful_shutdown();
            conn.await
        }
    }
}

/// Serves plain HTTP on an already bound listener (tests, or behind a TLS proxy).
pub async fn serve_plain(state: Arc<AppState>, listener: TcpListener) -> std::io::Result<()> {
    let app = router(state.clone());
    serve_with(state, app, listener, None, std::future::pending(), Duration::ZERO).await
}

/// Address for log lines and tests.
pub fn describe(addr: SocketAddr, tls: bool) -> String {
    format!("{}://{addr}", if tls { "https" } else { "http" })
}
