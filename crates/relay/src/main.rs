use std::sync::Arc;
use std::time::Duration;

use birdsong_relay::{Config, build_state, describe, metrics_router, notifier_from_env, router, serve_with, spawn_sweeper};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        return healthcheck().await;
    }
    // Logs carry counts and errors only: never frames, tokens, keys or full device ids.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();

    let config = Config::from_env()?;
    let listen = config.listen;
    let tls = match &config.tls {
        Some((cert, key)) => Some(birdsong_relay::tls_acceptor(cert, key)?),
        None => None,
    };
    let metrics_listen = config.metrics_listen;
    let state = build_state(config, notifier_from_env()?)?;
    let _sweeper = spawn_sweeper(&state);

    if let Some(addr) = metrics_listen {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!("private metrics on http://{addr}/metrics (no token: keep it off the internet)");
        let (s, app) = (state.clone(), metrics_router(state.clone()));
        tokio::spawn(async move { serve_with(s, app, listener, None, std::future::pending(), Duration::ZERO).await });
    }

    let listener = tokio::net::TcpListener::bind(listen).await?;
    if tls.is_some() {
        tracing::info!("birdsong-relay listening on {}", describe(listen, true));
    } else {
        tracing::info!("birdsong-relay listening on {} (put a TLS proxy in front)", describe(listen, false));
    }
    let app = router(state.clone());
    serve_with(Arc::clone(&state), app, listener, tls, shutdown_signal(), Duration::from_secs(10)).await?;
    tracing::info!("stopped");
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

/// `birdsong-relay healthcheck`: GET /healthz on the local listener (for container
/// health checks; plain HTTP only). Exits non-zero unless the answer is 200.
async fn healthcheck() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let config = Config::from_env()?;
    anyhow::ensure!(config.tls.is_none(), "healthcheck speaks plain HTTP; check https://<host>/healthz instead");
    let mut addr = config.listen;
    if addr.ip().is_unspecified() {
        addr.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    let check = async {
        let mut s = tokio::net::TcpStream::connect(addr).await?;
        s.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await?;
        let mut out = String::new();
        s.read_to_string(&mut out).await?;
        anyhow::Ok(out)
    };
    let out = tokio::time::timeout(Duration::from_secs(4), check).await??;
    anyhow::ensure!(out.starts_with("HTTP/1.1 200"), "unhealthy: {}", out.lines().next().unwrap_or(""));
    Ok(())
}
