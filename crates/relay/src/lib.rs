//! `birdsong-relay`: a small store-and-forward server for Birdsong device sync.
//!
//! Devices log in by signing a challenge with their Ed25519 key, then exchange
//! sealed frames (see `birdsong_sync::frame`) through per-device mailboxes. The relay
//! sees device ids, frame sizes (padded) and timing; it never sees keys or content.
//! See `docs/relay.md`.

pub mod config;
pub mod db;
pub mod limits;
pub mod push;
pub mod server;

use std::net::SocketAddr;
use std::sync::Arc;

pub use config::Config;
pub use server::{AppState, router};

/// Builds the shared state: opens the database and plugs in the wake notifier.
pub fn build_state(config: Config, notifier: Arc<dyn push::WakeNotifier>) -> anyhow::Result<Arc<AppState>> {
    let db = db::Db::open(&config.db_path)?;
    Ok(AppState::new(config, db, notifier))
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

/// Serves plain HTTP on an already bound listener (tests, or behind a TLS proxy).
pub async fn serve_plain(state: Arc<AppState>, listener: tokio::net::TcpListener) -> std::io::Result<()> {
    axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>()).await
}
