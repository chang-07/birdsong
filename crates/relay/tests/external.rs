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
use birdsong_sync::relay_proto::{ClientMsg, RelayErrorCode, ServerMsg, auth_message, split_delivery};
use birdsong_sync::transport::relay::{RelayConfig, RelayTransport};
use birdsong_sync::{ConnectionState, DeviceId, Identity, Transport, TransportEvent};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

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

// ---- The wire protocol without the client library ---------------------------------
//
// These tests speak the relay protocol by hand, so they cover replies the client
// library hides: error codes and messages, the login checks, and the close after a
// failed login. They use about 15 connections in total: the default per-IP connect
// limit (30 per minute) leaves room for one run per minute.

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn raw_connect() -> (Ws, Vec<u8>) {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("{}/v1/ws", url().trim_end_matches('/'))).await.unwrap();
    let ServerMsg::Challenge { proto, nonce } = next_msg(&mut ws).await else { panic!("expected a challenge") };
    assert_eq!(proto, 1);
    assert_eq!(nonce.len(), 32);
    (ws, nonce)
}

async fn send(ws: &mut Ws, msg: &ClientMsg) {
    ws.send(Message::Text(serde_json::to_string(msg).unwrap().into())).await.unwrap();
}

async fn send_text(ws: &mut Ws, text: &str) {
    ws.send(Message::Text(text.to_string().into())).await.unwrap();
}

/// Waits until the relay has handled everything sent before. Not the exact
/// `{"t":"ping"}`: a relay may answer that one out of order (the Cloudflare Worker
/// lets the runtime answer it without waking the session).
async fn barrier(ws: &mut Ws) {
    send_text(ws, r#"{"t":"ping","barrier":true}"#).await;
    assert_eq!(next_msg(ws).await, ServerMsg::Pong);
}

/// The next text message, parsed.
async fn next_msg(ws: &mut Ws) -> ServerMsg {
    loop {
        match tokio::time::timeout(WAIT, ws.next()).await.expect("a message in time") {
            Some(Ok(Message::Text(t))) => return serde_json::from_str(t.as_str()).unwrap(),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            other => panic!("expected a text message, got {other:?}"),
        }
    }
}

async fn next_error(ws: &mut Ws) -> (RelayErrorCode, String, Option<DeviceId>) {
    match next_msg(ws).await {
        ServerMsg::Error { code, message, to } => (code, message, to),
        other => panic!("expected an error, got {other:?}"),
    }
}

/// The relay closes the connection (a close frame or the end of the stream).
async fn closed(ws: &mut Ws) {
    loop {
        match tokio::time::timeout(WAIT, ws.next()).await.expect("closed in time") {
            None | Some(Err(_) | Ok(Message::Close(_))) => return,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(other)) => panic!("expected the connection to close, got {other:?}"),
        }
    }
}

fn auth(identity: &Identity, nonce: &[u8]) -> ClientMsg {
    let device = identity.device_id();
    ClientMsg::Auth {
        proto: 1,
        device,
        public_key: identity.public().sign,
        signature: identity.sign(&auth_message(nonce, &device)).to_vec(),
    }
}

/// Logs in and returns the socket and the `queued` count from `ready`.
async fn raw_login(identity: &Identity) -> (Ws, u64) {
    let (mut ws, nonce) = raw_connect().await;
    send(&mut ws, &auth(identity, &nonce)).await;
    match next_msg(&mut ws).await {
        ServerMsg::Ready { queued } => (ws, queued),
        other => panic!("expected ready, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs BIRDSONG_RELAY_URL"]
async fn root_names_the_relay() {
    let r = http_get("/", "").await;
    assert!(r.starts_with("HTTP/1.1 200") && r.contains("birdsong-relay"), "{r}");
}

#[tokio::test]
#[ignore = "needs BIRDSONG_RELAY_URL"]
async fn failed_logins_get_an_error_and_a_close() {
    let id = Identity::generate().unwrap();
    // A tampered signature.
    let (mut ws, nonce) = raw_connect().await;
    let ClientMsg::Auth { proto, device, public_key, mut signature } = auth(&id, &nonce) else { unreachable!() };
    signature[0] ^= 1;
    send(&mut ws, &ClientMsg::Auth { proto, device, public_key, signature }).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::AuthFailed, "bad signature".into(), None));
    closed(&mut ws).await;
    // A device id that is not derived from the key.
    let (mut ws, nonce) = raw_connect().await;
    let other = Identity::generate().unwrap();
    let ClientMsg::Auth { proto, public_key, signature, .. } = auth(&id, &nonce) else { unreachable!() };
    send(&mut ws, &ClientMsg::Auth { proto, device: other.device_id(), public_key, signature }).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::AuthFailed, "device id does not match key".into(), None));
    closed(&mut ws).await;
    // Another protocol version.
    let (mut ws, nonce) = raw_connect().await;
    let ClientMsg::Auth { device, public_key, signature, .. } = auth(&id, &nonce) else { unreachable!() };
    send(&mut ws, &ClientMsg::Auth { proto: 2, device, public_key, signature }).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::UnsupportedVersion, "unsupported relay protocol".into(), None));
    closed(&mut ws).await;
    // Anything but auth first.
    let (mut ws, _) = raw_connect().await;
    send(&mut ws, &ClientMsg::Ping).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::AuthFailed, "expected auth".into(), None));
    closed(&mut ws).await;
}

#[tokio::test]
#[ignore = "needs BIRDSONG_RELAY_URL"]
async fn bad_requests_get_the_right_error() {
    let (me, peer) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (mut ws, queued) = raw_login(&me).await;
    assert_eq!(queued, 0);

    send(&mut ws, &ClientMsg::Ping).await;
    assert_eq!(next_msg(&mut ws).await, ServerMsg::Pong);
    barrier(&mut ws).await; // unknown fields are ignored

    send_text(&mut ws, r#"{"t":"nonsense"}"#).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::BadRequest, "unreadable message".into(), None));
    send_text(&mut ws, "not json").await;
    assert_eq!(next_error(&mut ws).await.1, "unreadable message");
    send_text(&mut ws, r#"{"t":"grant","peer":"zz"}"#).await;
    assert_eq!(next_error(&mut ws).await.1, "unreadable message");

    let nonce = [0u8; 32];
    send(&mut ws, &auth(&me, &nonce)).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::BadRequest, "already logged in".into(), None));

    send(&mut ws, &ClientMsg::Ack { ids: (1..=257).collect() }).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::BadRequest, "too many ids in one ack".into(), None));

    ws.send(Message::Binary(vec![1, 3, 0, 0].into())).await.unwrap();
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::BadRequest, "malformed frame".into(), None));

    let forged = data_frame(&peer, &me, 1);
    ws.send(Message::Binary(forged.into())).await.unwrap();
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::BadRequest, "frame sender must be this device".into(), None));

    let key = birdsong_sync::crypto::SecretKey([3; 32]);
    let pair_req = seal_frame(&key, FrameKind::PairRequest, me.device_id(), peer.device_id(), 1, b"x").unwrap();
    ws.send(Message::Binary(pair_req.clone().into())).await.unwrap();
    assert_eq!(next_error(&mut ws).await.1, "frame sender must be this device", "pair requests go through pair_post");

    // 1 MiB + 1 byte: over the frame limit but under the message limit.
    ws.send(Message::Binary(vec![1u8; 1024 * 1024 + 1].into())).await.unwrap();
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::TooLarge, "frame too large".into(), None));

    ws.send(Message::Binary(data_frame(&me, &peer, 1).into())).await.unwrap();
    assert_eq!(
        next_error(&mut ws).await,
        (RelayErrorCode::NotAuthorized, "not paired with that device".into(), Some(peer.device_id()))
    );

    send(&mut ws, &ClientMsg::Grant { peer: peer.device_id() }).await;
    assert_eq!(
        next_error(&mut ws).await,
        (RelayErrorCode::NotAuthorized, "no pair request from that device".into(), Some(peer.device_id()))
    );

    send(&mut ws, &ClientMsg::PairPost { token: [7; 32], frame: pair_req }).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::NotAuthorized, "unknown or expired pairing code".into(), None));
    let wrong_kind = data_frame(&me, &peer, 2);
    send(&mut ws, &ClientMsg::PairPost { token: [7; 32], frame: wrong_kind }).await;
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::BadRequest, "not a pair request from this device".into(), None));

    // At most 8 open pairing codes per device.
    let expires_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 600;
    for n in 0..9u8 {
        send(&mut ws, &ClientMsg::PairOpen { token_hash: [n; 32], expires_at }).await;
    }
    assert_eq!(next_error(&mut ws).await, (RelayErrorCode::QuotaExceeded, "too many open pairing codes".into(), None));

    // Push tokens (valid or not) and revokes of strangers get no reply.
    send(&mut ws, &ClientMsg::PushToken { token: Some("a1b2c3".into()) }).await;
    send(&mut ws, &ClientMsg::PushToken { token: Some("not hex!".into()) }).await;
    send(&mut ws, &ClientMsg::PushToken { token: None }).await;
    send(&mut ws, &ClientMsg::Revoke { peer: peer.device_id() }).await;
    barrier(&mut ws).await;
}

#[tokio::test]
#[ignore = "needs BIRDSONG_RELAY_URL"]
async fn revoke_drops_waiting_frames_and_unacked_frames_come_again() {
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(&hub_id);
    let phone = client(&phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;
    hub.close().await;
    drop(hub);
    tokio::time::sleep(Duration::from_millis(300)).await;
    for n in 1..=2 {
        phone.send(hub_id.device_id(), data_frame(&phone_id, &hub_id, n)).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The hub logs in, reads both frames and acknowledges neither.
    let (mut ws, queued) = raw_login(&hub_id).await;
    assert_eq!(queued, 2);
    let mut ids = Vec::new();
    for _ in 0..2 {
        match tokio::time::timeout(WAIT, ws.next()).await.unwrap() {
            Some(Ok(Message::Binary(b))) => {
                let (id, frame) = split_delivery(&b).unwrap();
                assert_eq!(FrameHeader::parse(frame).unwrap().sender, phone_id.device_id());
                ids.push(id);
            }
            other => panic!("expected a delivery, got {other:?}"),
        }
    }
    assert!(ids[0] < ids[1], "delivery ids increase");
    drop(ws);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Unacknowledged: they come again. Ack the first, then revoke the phone.
    let (mut ws, queued) = raw_login(&hub_id).await;
    assert_eq!(queued, 2);
    let mut again = Vec::new();
    for _ in 0..2 {
        let Some(Ok(Message::Binary(b))) = tokio::time::timeout(WAIT, ws.next()).await.unwrap() else { panic!() };
        again.push(split_delivery(&b).unwrap().0);
    }
    assert_eq!(again, ids);
    send(&mut ws, &ClientMsg::Ack { ids: vec![ids[0]] }).await;
    send(&mut ws, &ClientMsg::Revoke { peer: phone_id.device_id() }).await;
    barrier(&mut ws).await;
    drop(ws);
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (mut ws, queued) = raw_login(&hub_id).await;
    assert_eq!(queued, 0, "the revoke deleted the frame that was still waiting");
    // Both directions are cut.
    ws.send(Message::Binary(data_frame(&hub_id, &phone_id, 1).into())).await.unwrap();
    assert_eq!(next_error(&mut ws).await.0, RelayErrorCode::NotAuthorized);
    let mut events = phone.subscribe();
    phone.send(hub_id.device_id(), data_frame(&phone_id, &hub_id, 3)).await.unwrap();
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

#[tokio::test]
#[ignore = "needs BIRDSONG_RELAY_URL"]
async fn a_newer_login_replaces_the_older_connection() {
    let id = Identity::generate().unwrap();
    let (mut first, _) = raw_login(&id).await;
    let (mut second, _) = raw_login(&id).await;
    closed(&mut first).await;
    send(&mut second, &ClientMsg::Ping).await;
    assert_eq!(next_msg(&mut second).await, ServerMsg::Pong);
}
