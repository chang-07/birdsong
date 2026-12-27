//! Smoke tests against a running relay (a container, a staging host). The in-process
//! tests in `relay.rs` cover the same flows with access to the relay's state; these
//! only use the network, like real devices.
//!
//! ```text
//! BIRDSONG_RELAY_URL=ws://127.0.0.1:8443 [BIRDSONG_RELAY_METRICS_TOKEN=...] \
//!   cargo test -p birdsong-relay --test external -- --ignored --test-threads 1
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::sync::Arc;
use std::time::Duration;

use birdsong_sync::frame::{FrameHeader, FrameKind, seal_frame};
use birdsong_sync::pairing::PhonePairing;
use birdsong_sync::transport::relay::{RelayConfig, RelayTransport};
use birdsong_sync::{ConnectionState, Identity, Transport, TransportEvent};

const WAIT: Duration = Duration::from_secs(15);

fn url() -> String {
    std::env::var("BIRDSONG_RELAY_URL").expect("set BIRDSONG_RELAY_URL, e.g. ws://127.0.0.1:8443")
}

fn client(identity: &Identity) -> Arc<RelayTransport> {
    let mut cfg = RelayConfig::new(url());
    cfg.reconnect_min = Duration::from_millis(100);
    cfg.reconnect_max = Duration::from_millis(500);
    Arc::new(RelayTransport::start(identity, cfg))
}

async fn connected(t: &RelayTransport) {
    tokio::time::timeout(WAIT, async {
        while t.state() != ConnectionState::Connected {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("connected");
}

async fn link(hub_id: &Identity, hub: &RelayTransport, phone_id: &Identity, phone: &RelayTransport) {
    let offer = birdsong_sync::PairingOffer::new(hub_id, "hub", None, None, 300).unwrap();
    let slot = offer.slot().unwrap();
    hub.open_pairing(&slot).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (_, req) = PhonePairing::start(offer, phone_id, "p", "ios").unwrap();
    phone.send_pairing(hub_id.device_id(), &slot, req).await.unwrap();
    let got = tokio::time::timeout(WAIT, hub.recv()).await.unwrap().unwrap();
    assert_eq!(got.from, phone_id.device_id());
    hub.authorize_peer(phone_id.device_id()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
}

fn data_frame(from: &Identity, to: &Identity, n: u64) -> Vec<u8> {
    let key = birdsong_sync::crypto::SecretKey([3; 32]);
    seal_frame(&key, FrameKind::Data, from.device_id(), to.device_id(), n, b"opaque").unwrap()
}

async fn http_get(path: &str, extra: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let host = url().trim_start_matches("ws://").trim_end_matches('/').to_string();
    let mut s = tokio::net::TcpStream::connect(&host).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
#[ignore = "needs BIRDSONG_RELAY_URL"]
async fn health_and_metrics() {
    let h = http_get("/healthz", "").await;
    assert!(h.starts_with("HTTP/1.1 200") && h.contains(r#""status":"ok""#), "{h}");
    let m = http_get("/metrics", "").await;
    assert!(m.starts_with("HTTP/1.1 401") || m.starts_with("HTTP/1.1 404"), "metrics are never open: {m}");
    if let Ok(token) = std::env::var("BIRDSONG_RELAY_METRICS_TOKEN") {
        let m = http_get("/metrics", &format!("Authorization: Bearer {token}\r\n")).await;
        assert!(m.starts_with("HTTP/1.1 200") && m.contains("birdsong_relay_sessions"), "{m}");
    }
}

#[tokio::test]
#[ignore = "needs BIRDSONG_RELAY_URL"]
async fn offline_delivery_after_pairing() {
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(&hub_id);
    let phone = client(&phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;
    phone.close().await;
    drop(phone);
    tokio::time::sleep(Duration::from_millis(200)).await;
    for n in 1..=3 {
        hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, n)).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let phone = client(&phone_id);
    let mut counters = Vec::new();
    for _ in 0..3 {
        let f = tokio::time::timeout(WAIT, phone.recv()).await.unwrap().unwrap();
        assert_eq!(f.from, hub_id.device_id());
        counters.push(FrameHeader::parse(&f.frame).unwrap().counter);
    }
    assert_eq!(counters, vec![1, 2, 3]);
    // Acked frames are gone: a fresh connection gets nothing.
    tokio::time::sleep(Duration::from_millis(300)).await;
    phone.close().await;
    drop(phone);
    let phone = client(&phone_id);
    connected(&phone).await;
    assert!(tokio::time::timeout(Duration::from_millis(800), phone.recv()).await.is_err(), "nothing left");
}

#[tokio::test]
#[ignore = "needs BIRDSONG_RELAY_URL"]
async fn unpaired_devices_are_refused() {
    let (a_id, b_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let a = client(&a_id);
    connected(&a).await;
    let mut events = a.subscribe();
    a.send(b_id.device_id(), data_frame(&a_id, &b_id, 1)).await.unwrap();
    let reason = tokio::time::timeout(WAIT, async {
        loop {
            if let Ok(TransportEvent::Rejected { reason, .. }) = events.recv().await {
                return reason;
            }
        }
    })
    .await
    .unwrap();
    assert!(reason.contains("not paired"), "{reason}");
}
