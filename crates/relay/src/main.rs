use std::net::SocketAddr;
use std::sync::Arc;

use birdsong_relay::{Config, build_state, push, router, spawn_sweeper};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Logs carry counts and errors only: never frames, tokens or full device ids.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,tower_http=warn")),
        )
        .with_target(false)
        .init();

    let config = Config::from_env()?;
    let listen = config.listen;
    let tls = config.tls.clone();
    let state = build_state(config, Arc::new(push::NoopNotifier))?;
    let _sweeper = spawn_sweeper(&state);
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();

    match tls {
        Some((cert, key)) => {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
            let handle = axum_server::Handle::new();
            let h = handle.clone();
            tokio::spawn(async move {
                shutdown_signal().await;
                h.graceful_shutdown(Some(std::time::Duration::from_secs(10)));
            });
            tracing::info!("birdsong-relay listening on https://{listen}");
            axum_server::bind_rustls(listen, tls).handle(handle).serve(app).await?;
        }
        None => {
            tracing::info!("birdsong-relay listening on http://{listen} (put a TLS proxy in front)");
            let listener = tokio::net::TcpListener::bind(listen).await?;
            axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await?;
        }
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}
