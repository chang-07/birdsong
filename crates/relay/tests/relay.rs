//! The relay over real WebSockets on localhost, driven by birdsong-sync's client.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, AccountKind, IncomingMessage, Store};
use birdsong_relay::{AppState, Config, build_state, config, push, serve_plain};
use birdsong_sync::frame::{FrameKind, seal_frame};
use birdsong_sync::hub::{Hub, HubConfig, HubEvent, HubState, StoreCommandHandler};
use birdsong_sync::pairing::PhonePairing;
use birdsong_sync::relay_proto::{ClientMsg, RelayErrorCode, ServerMsg, auth_message};
use birdsong_sync::replica::{MemoryReplica, PhoneClient, PhoneEvent, pair};
use birdsong_sync::transport::relay::{RelayConfig, RelayTransport};
use birdsong_sync::{ConnectionState, DeviceId, Identity, ReplicaPolicy, Transport, TransportEvent};
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct RecordingNotifier {
    woken: Mutex<Vec<(DeviceId, String)>>,
    /// Tokens the fake push service calls unregistered (APNs 410).
    gone: Mutex<Vec<String>>,
}

#[async_trait]
impl push::WakeNotifier for RecordingNotifier {
    async fn wake(&self, device: DeviceId, token: &str) -> Result<(), push::WakeError> {
        self.woken.lock().push((device, token.to_string()));
        if self.gone.lock().iter().any(|t| t == token) {
            return Err(push::WakeError::Unregistered);
        }
        Ok(())
    }
}

struct Relay {
    url: String,
    addr: std::net::SocketAddr,
    state: Arc<AppState>,
    notifier: Arc<RecordingNotifier>,
}

async fn start_with(config: Config) -> Relay {
    let notifier = Arc::new(RecordingNotifier::default());
    let state = build_state(Config { db_path: ":memory:".into(), ..config }, notifier.clone()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_plain(state.clone(), listener));
    Relay { url: format!("ws://{addr}"), addr, state, notifier }
}

async fn start() -> Relay {
    start_with(Config::default()).await
}

fn client(relay: &Relay, identity: &Identity) -> Arc<RelayTransport> {
    let mut cfg = RelayConfig::new(relay.url.clone());
    cfg.reconnect_min = Duration::from_millis(50);
    cfg.reconnect_max = Duration::from_millis(200);
    Arc::new(RelayTransport::start(identity, cfg))
}

async fn connected(t: &RelayTransport) {
    tokio::time::timeout(WAIT, async {
        while t.state() != ConnectionState::Connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("connected");
}

async fn rejected(events: &mut tokio::sync::broadcast::Receiver<TransportEvent>) -> String {
    tokio::time::timeout(WAIT, async {
        loop {
            if let Ok(TransportEvent::Rejected { reason, .. }) = events.recv().await {
                return reason;
            }
        }
    })
    .await
    .expect("a rejection")
}

/// Pairs `phone` with `hub` at the relay level only (no sync state): open a slot,
/// post a real pair request, grant.
async fn link(hub_id: &Identity, hub: &RelayTransport, phone_id: &Identity, phone: &RelayTransport) {
    let offer = birdsong_sync::PairingOffer::new(hub_id, "hub", None, None, 300).unwrap();
    let slot = offer.slot().unwrap();
    hub.open_pairing(&slot).await.unwrap();
    // Let the slot land before the phone posts.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (_, req) = PhonePairing::start(offer, phone_id, "p", "ios").unwrap();
    phone.send_pairing(hub_id.device_id(), &slot, req).await.unwrap();
    let got = tokio::time::timeout(WAIT, hub.recv()).await.unwrap().unwrap();
    assert_eq!(got.from, phone_id.device_id());
    hub.authorize_peer(phone_id.device_id()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
}

fn data_frame(from: &Identity, to: &Identity, n: u64) -> Vec<u8> {
    // The relay never opens frames, so any key will do here.
    let key = birdsong_sync::crypto::SecretKey([3; 32]);
    seal_frame(&key, FrameKind::Data, from.device_id(), to.device_id(), n, b"opaque").unwrap()
}

async fn http_get(addr: std::net::SocketAddr, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: relay\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn health_endpoint() {
    let r = start().await;
    let resp = http_get(r.addr, "/healthz").await;
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert!(resp.contains(r#""status":"ok""#));
}

async fn raw_login(r: &Relay, identity: &Identity, tamper: bool) -> ServerMsg {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("{}/v1/ws", r.url)).await.unwrap();
    let Some(Ok(Message::Text(t))) = ws.next().await else { panic!("no challenge") };
    let ServerMsg::Challenge { nonce, .. } = serde_json::from_str(t.as_str()).unwrap() else { panic!() };
    let device = identity.device_id();
    let mut signature = identity.sign(&auth_message(&nonce, &device)).to_vec();
    if tamper {
        signature[0] ^= 1;
    }
    let auth = ClientMsg::Auth { proto: 1, device, public_key: identity.public().sign, signature };
    ws.send(Message::Text(serde_json::to_string(&auth).unwrap().into())).await.unwrap();
    let Some(Ok(Message::Text(t))) = ws.next().await else { panic!("no reply") };
    serde_json::from_str(t.as_str()).unwrap()
}

#[tokio::test]
async fn login_needs_a_valid_signature() {
    let r = start().await;
    let id = Identity::generate().unwrap();
    assert!(matches!(raw_login(&r, &id, false).await, ServerMsg::Ready { queued: 0 }));
    assert!(matches!(raw_login(&r, &id, true).await, ServerMsg::Error { code: RelayErrorCode::AuthFailed, .. }));
}

#[tokio::test]
async fn frames_are_stored_until_the_recipient_connects_and_acks() {
    let r = start().await;
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(&r, &hub_id);
    let phone = client(&r, &phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;

    // Phone goes offline; hub sends two frames.
    phone.close().await;
    drop(phone);
    tokio::time::sleep(Duration::from_millis(100)).await;
    hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, 1)).await.unwrap();
    hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, 2)).await.unwrap();
    tokio::time::timeout(WAIT, async {
        while r.state.db.queued(&phone_id.device_id()).unwrap() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Phone comes back: both arrive in order, then the mailbox is empty.
    let phone = client(&r, &phone_id);
    let a = tokio::time::timeout(WAIT, phone.recv()).await.unwrap().unwrap();
    let b = tokio::time::timeout(WAIT, phone.recv()).await.unwrap().unwrap();
    assert_eq!(a.from, hub_id.device_id());
    // Frames carry random nonces, so compare their counters.
    let counter = |f: &[u8]| birdsong_sync::frame::FrameHeader::parse(f).unwrap().counter;
    assert_eq!((counter(&a.frame), counter(&b.frame)), (1, 2));
    tokio::time::timeout(WAIT, async {
        while r.state.db.queued(&phone_id.device_id()).unwrap() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("acked frames are deleted");
}

#[tokio::test]
async fn unpaired_devices_cannot_send() {
    let r = start().await;
    let (a_id, b_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let a = client(&r, &a_id);
    let b = client(&r, &b_id);
    connected(&a).await;
    connected(&b).await;
    let mut events = a.subscribe();
    a.send(b_id.device_id(), data_frame(&a_id, &b_id, 1)).await.unwrap();
    assert!(rejected(&mut events).await.contains("not paired"));
    // A device cannot grant itself access to someone else's mailbox.
    a.authorize_peer(b_id.device_id()).await.unwrap();
    assert!(rejected(&mut events).await.contains("no pair request"));
    // Forged sender in the header is refused.
    let c_id = Identity::generate().unwrap();
    a.send(b_id.device_id(), data_frame(&c_id, &b_id, 1)).await.unwrap();
    assert!(rejected(&mut events).await.contains("sender"));
    assert_eq!(r.state.db.queued(&b_id.device_id()).unwrap(), 0);
}

#[tokio::test]
async fn revoke_cuts_the_link_and_drops_waiting_frames() {
    let r = start().await;
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(&r, &hub_id);
    let phone = client(&r, &phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;
    hub.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    phone.send(hub_id.device_id(), data_frame(&phone_id, &hub_id, 1)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(r.state.db.queued(&hub_id.device_id()).unwrap(), 1);
    // Hub revokes before reading: the waiting frame is deleted.
    r.state.db.revoke(&hub_id.device_id(), &phone_id.device_id()).unwrap();
    assert_eq!(r.state.db.queued(&hub_id.device_id()).unwrap(), 0);
    let mut events = phone.subscribe();
    phone.send(hub_id.device_id(), data_frame(&phone_id, &hub_id, 2)).await.unwrap();
    assert!(rejected(&mut events).await.contains("not paired"));
}

#[tokio::test]
async fn mailbox_quota_is_enforced() {
    let r = start_with(Config { mailbox_max_frames: 2, ..Config::default() }).await;
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(&r, &hub_id);
    let phone = client(&r, &phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;
    phone.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut events = hub.subscribe();
    for n in 1..=3 {
        hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, n)).await.unwrap();
    }
    assert!(rejected(&mut events).await.contains("full"));
    assert_eq!(r.state.db.queued(&phone_id.device_id()).unwrap(), 2);
}

#[tokio::test]
async fn connections_are_rate_limited_per_ip() {
    let r = start_with(Config { connects_per_minute: 2, ..Config::default() }).await;
    let url = format!("{}/v1/ws", r.url);
    assert!(tokio_tungstenite::connect_async(url.as_str()).await.is_ok());
    assert!(tokio_tungstenite::connect_async(url.as_str()).await.is_ok());
    let third = tokio_tungstenite::connect_async(url.as_str()).await;
    match third {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 429),
        other => panic!("expected 429, got {other:?}"),
    }
}

#[tokio::test]
async fn offline_phone_with_push_token_is_woken() {
    let r = start().await;
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(&r, &hub_id);
    let phone = client(&r, &phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;
    phone.register_push_token("abc123").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    phone.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, 1)).await.unwrap();
    hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, 2)).await.unwrap();
    tokio::time::timeout(WAIT, async {
        while r.notifier.woken.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let woken = r.notifier.woken.lock().clone();
    assert_eq!(woken, vec![(phone_id.device_id(), "abc123".to_string())], "one wake per minute at most");
}

fn store() -> Arc<Store> {
    let s = Store::in_memory().unwrap();
    s.upsert_account(&Account {
        id: "mail".into(),
        kind: AccountKind::Email,
        label: "Mail".into(),
        self_handle: "me@x".into(),
        color_hex: "#000".into(),
    })
    .unwrap();
    s.ingest(
        "mail",
        AccountKind::Email,
        &IncomingMessage {
            external_id: "m1".into(),
            thread_key: "t".into(),
            thread_title: "Lunch".into(),
            sender_name: "Sam".into(),
            sender_handle: "sam@x".into(),
            sent_at: birdsong_core::now_millis(),
            body: "lunch at noon?".into(),
            ..Default::default()
        },
    )
    .unwrap();
    Arc::new(s)
}

#[tokio::test]
async fn hub_and_phone_sync_through_the_relay() {
    let r = start().await;
    let store = store();
    let state = HubState::new().unwrap();
    let hub_identity = state.identity.clone();
    let hub_t = client(&r, &hub_identity);
    connected(&hub_t).await;
    let mut hub = Hub::new(
        store.clone(),
        hub_t.clone(),
        Arc::new(StoreCommandHandler::new(store.clone(), None)),
        state,
        None,
        HubConfig::default(),
    )
    .unwrap();
    let mut hub_events = hub.subscribe();
    let offer = hub.start_pairing(Some(r.url.clone()), None, Duration::from_secs(120)).await.unwrap();
    let qr = offer.encode();
    let (ctl, ctl_rx) = tokio::sync::mpsc::channel(4);
    let hub_task = tokio::spawn(hub.run(ctl_rx, Duration::from_millis(50)));
    tokio::time::sleep(Duration::from_millis(100)).await;

    // The phone scans the QR code and pairs through the relay named in it.
    let scanned = birdsong_sync::PairingOffer::decode(&qr).unwrap();
    let phone_identity = Identity::generate().unwrap();
    let phone_t = client(&r, &phone_identity);
    connected(&phone_t).await;
    let (link, sas) = pair(&*phone_t, &phone_identity, scanned, "iPhone", "ios", WAIT).await.unwrap();
    match tokio::time::timeout(WAIT, hub_events.recv()).await.unwrap().unwrap() {
        HubEvent::DevicePaired { sas: hub_sas, .. } => assert_eq!(hub_sas, sas),
        other => panic!("{other:?}"),
    }

    let client = PhoneClient::new(link, MemoryReplica::new(), phone_t.clone(), ReplicaPolicy::default());
    let mut events = client.subscribe();
    let phone_task = tokio::spawn(client.run());
    let first = tokio::time::timeout(WAIT, events.recv()).await.unwrap().unwrap();
    assert!(matches!(first, PhoneEvent::Synced { snapshot: true, .. }), "{first:?}");

    // Live changes flow too.
    store.set_muted(&store.recent_conversation_ids(0, 1).unwrap()[0], true).unwrap();
    loop {
        let e = tokio::time::timeout(WAIT, events.recv()).await.unwrap().unwrap();
        if matches!(e, PhoneEvent::Synced { snapshot: false, records, .. } if records > 0) {
            break;
        }
    }

    // Revoke from the Mac; the phone hears it and the relay forgets the link.
    let (reply, rx) = tokio::sync::oneshot::channel();
    ctl.send(birdsong_sync::hub::HubControl::Revoke { device: phone_identity.device_id(), reply }).await.unwrap();
    assert!(rx.await.unwrap().unwrap());
    let client = tokio::time::timeout(WAIT, phone_task).await.unwrap().unwrap();
    assert!(client.is_revoked());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!r.state.db.authorized(&hub_identity.device_id(), &phone_identity.device_id()).unwrap());
    drop(ctl);
    let _ = tokio::time::timeout(WAIT, hub_task).await;
}

#[tokio::test]
async fn relay_never_stores_plaintext() {
    let r = start().await;
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(&r, &hub_id);
    let phone = client(&r, &phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;
    phone.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let key = birdsong_sync::crypto::SecretKey([9; 32]);
    let secret = b"the secret lunch plan with Sam";
    let frame = seal_frame(&key, FrameKind::Data, hub_id.device_id(), phone_id.device_id(), 1, secret).unwrap();
    hub.send(phone_id.device_id(), frame).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stored = r.state.db.fetch(&phone_id.device_id(), 0, 10, 0).unwrap();
    assert_eq!(stored.len(), 1);
    let bytes = &stored[0].1;
    assert!(!bytes.windows(secret.len()).any(|w| w == secret));
    assert_eq!((bytes.len() - 66 - 16) % 256, 0, "padded to a bucket");
}

async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !f() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Hub and phone linked; the phone registered `token` and then went offline.
async fn offline_phone(r: &Relay, token: &str) -> (Identity, Arc<RelayTransport>, Identity) {
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(r, &hub_id);
    let phone = client(r, &phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;
    phone.register_push_token(token).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    phone.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    (hub_id, hub, phone_id)
}

#[tokio::test]
async fn wakes_coalesce_into_one_trailing_push() {
    let r = start_with(Config { wake_interval: Duration::from_millis(800), ..Config::default() }).await;
    let (hub_id, hub, phone_id) = offline_phone(&r, "tok1").await;
    for n in 1..=5 {
        hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, n)).await.unwrap();
    }
    wait_until("first push", || r.notifier.woken.lock().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.notifier.woken.lock().len(), 1, "nothing more inside the interval");
    wait_until("trailing push", || r.notifier.woken.lock().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(r.notifier.woken.lock().len(), 2, "five frames, two pushes");
    let m = r.state.render_metrics();
    assert!(m.contains("birdsong_relay_pushes_sent_total 2\n"), "{m}");
    assert!(m.contains("birdsong_relay_pushes_coalesced_total 4\n"), "{m}");
}

#[tokio::test]
async fn unregistered_push_tokens_are_dropped() {
    let r = start().await;
    r.notifier.gone.lock().push("deadtoken".into());
    let (hub_id, hub, phone_id) = offline_phone(&r, "deadtoken").await;
    assert_eq!(r.state.db.push_token(&phone_id.device_id()).unwrap().as_deref(), Some("deadtoken"));
    hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, 1)).await.unwrap();
    wait_until("token dropped", || r.state.db.push_token(&phone_id.device_id()).unwrap().is_none()).await;
    assert!(r.state.render_metrics().contains("birdsong_relay_push_tokens_dropped_total 1\n"));
}

async fn http_get_with(addr: std::net::SocketAddr, path: &str, extra: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: relay\r\n{extra}Connection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn metrics_need_the_token_and_carry_no_device_data() {
    let r = start().await;
    assert!(http_get(r.addr, "/metrics").await.starts_with("HTTP/1.1 404"), "off without a token");

    let r = start_with(Config { metrics_token: Some(config::Secret::new("s3cret")), ..Config::default() }).await;
    let id = Identity::generate().unwrap();
    assert!(matches!(raw_login(&r, &id, false).await, ServerMsg::Ready { .. }));
    assert!(http_get(r.addr, "/metrics").await.starts_with("HTTP/1.1 401"));
    assert!(http_get_with(r.addr, "/metrics", "Authorization: Bearer nope\r\n").await.starts_with("HTTP/1.1 401"));
    let ok = http_get_with(r.addr, "/metrics", "Authorization: Bearer s3cret\r\n").await;
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    assert!(ok.contains("birdsong_relay_logins_total 1\n"), "{ok}");
    assert!(ok.contains("birdsong_relay_devices 1\n"), "{ok}");
    assert!(!ok.to_lowercase().contains(&id.device_id().to_hex()), "no device ids");
    assert!(!ok.contains("127.0.0.1"), "no addresses");
}

#[tokio::test]
async fn session_caps_refuse_extra_connections() {
    let r = start_with(Config { max_connections_per_ip: 2, ..Config::default() }).await;
    let url = format!("{}/v1/ws", r.url);
    let a = tokio_tungstenite::connect_async(url.as_str()).await.unwrap();
    let b = tokio_tungstenite::connect_async(url.as_str()).await.unwrap();
    match tokio_tungstenite::connect_async(url.as_str()).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => assert_eq!(resp.status(), 503),
        other => panic!("expected 503, got {other:?}"),
    }
    drop(a);
    wait_until("slot freed", || r.state.sessions() < 2).await;
    assert!(tokio_tungstenite::connect_async(url.as_str()).await.is_ok(), "a closed session frees its slot");
    drop(b);
}

#[tokio::test]
async fn slow_request_heads_are_cut_off() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let r = start_with(Config { header_timeout: Duration::from_millis(300), ..Config::default() }).await;
    let mut s = tokio::net::TcpStream::connect(r.addr).await.unwrap();
    s.write_all(b"GET /healthz HTTP/1.1\r\nHost: re").await.unwrap();
    let mut buf = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(3), s.read_to_end(&mut buf)).await;
    assert!(read.is_ok(), "the relay closed the slow connection");
    wait_until("pending drained", || r.state.render_metrics().contains("birdsong_relay_pending_connections 0\n")).await;
}

#[tokio::test]
async fn new_device_registrations_are_rate_limited_per_ip() {
    let r = start_with(Config { registrations_per_hour: 2, ..Config::default() }).await;
    let ids: Vec<Identity> = (0..3).map(|_| Identity::generate().unwrap()).collect();
    assert!(matches!(raw_login(&r, &ids[0], false).await, ServerMsg::Ready { .. }));
    assert!(matches!(raw_login(&r, &ids[1], false).await, ServerMsg::Ready { .. }));
    assert!(matches!(
        raw_login(&r, &ids[2], false).await,
        ServerMsg::Error { code: RelayErrorCode::RateLimited, .. }
    ));
    // Known devices still log in.
    assert!(matches!(raw_login(&r, &ids[0], false).await, ServerMsg::Ready { .. }));
}

#[tokio::test]
async fn store_limit_refuses_frames() {
    let r = start_with(Config { store_max_bytes: 600, ..Config::default() }).await;
    let (hub_id, phone_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let hub = client(&r, &hub_id);
    let phone = client(&r, &phone_id);
    connected(&hub).await;
    connected(&phone).await;
    link(&hub_id, &hub, &phone_id, &phone).await;
    phone.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut events = hub.subscribe();
    for n in 1..=4 {
        hub.send(phone_id.device_id(), data_frame(&hub_id, &phone_id, n)).await.unwrap();
    }
    assert!(rejected(&mut events).await.contains("storage is full"));
    assert!(r.state.db.totals().1 <= 600);
}
