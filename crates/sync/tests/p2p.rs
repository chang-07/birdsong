//! End-to-end tests of the iroh peer-to-peer transport: two endpoints in one
//! process over loopback. Public relays, DNS discovery, mDNS and port mapping are
//! off, so nothing leaves the machine.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use ::core::prelude::v1::test;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{Account, AccountKind, IncomingMessage, Store};
use birdsong_sync::hub::{Hub, HubConfig, HubControl, HubEvent, HubState, StoreCommandHandler};
use birdsong_sync::replica::{HubLink, MemoryReplica, PhoneClient, PhoneEvent, pair};
use birdsong_sync::transport::p2p::{IrohConfig, IrohTransport, P2pHint};
use birdsong_sync::{
    Command, CommandOutcome, ConnectionState, Identity, PairingOffer, ReplicaPolicy, Transport, TransportEvent,
    TransportMode,
};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

const DAY: i64 = 86_400_000;
const WAIT: Duration = Duration::from_secs(20);

fn store() -> Arc<Store> {
    let s = Store::in_memory().unwrap();
    s.upsert_account(&Account {
        id: "mail".into(),
        kind: AccountKind::Email,
        label: "MAIL".into(),
        self_handle: "me@mail".into(),
        color_hex: "#123456".into(),
    })
    .unwrap();
    let t = birdsong_core::now_millis();
    s.ingest("mail", AccountKind::Email, &msg("m1", t - 2 * DAY, "hello")).unwrap();
    s.ingest("mail", AccountKind::Email, &msg("m2", t - DAY, "how are you")).unwrap();
    Arc::new(s)
}

fn msg(id: &str, at: i64, body: &str) -> IncomingMessage {
    IncomingMessage {
        external_id: id.into(),
        thread_key: "t1".into(),
        thread_title: "Thread t1".into(),
        participants: vec!["sam@x.test".into()],
        sender_name: "Sam".into(),
        sender_handle: "sam@x.test".into(),
        sent_at: at,
        body: body.into(),
        ..Default::default()
    }
}

fn config(bind: SocketAddr) -> IrohConfig {
    IrohConfig { bind_addr: Some(bind), ..IrohConfig::loopback() }
}

fn any_port() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

struct HubSide {
    control: mpsc::Sender<HubControl>,
    task: JoinHandle<()>,
    t: Arc<IrohTransport>,
    events: broadcast::Receiver<HubEvent>,
    addr: SocketAddr,
}

/// Starts (or restarts) a hub from the state saved at `state_path`.
async fn hub_up(store: Arc<Store>, state_path: &Path, bind: SocketAddr) -> HubSide {
    let state = HubState::load_or_create(state_path).unwrap();
    // A restarted hub binds its old port; the OS may need a moment to free it.
    let mut tries = 0;
    let t = loop {
        match IrohTransport::start(&state.identity, config(bind)).await {
            Ok(t) => break Arc::new(t),
            Err(e) if tries < 50 => {
                tries += 1;
                eprintln!("bind retry: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => panic!("bind failed: {e}"),
        }
    };
    // The allow-list lives in memory: a restarted hub learns its devices again.
    for d in &state.devices {
        t.authorize_peer(d.id).await.unwrap();
    }
    let handler = Arc::new(StoreCommandHandler::new(store.clone(), None));
    let hub = Hub::new(
        store,
        t.clone(),
        handler,
        state,
        Some(state_path.to_path_buf()),
        HubConfig { name: "Test Mac".into(), ..Default::default() },
    )
    .unwrap();
    let events = hub.subscribe();
    let (control, rx) = mpsc::channel(8);
    let task = tokio::spawn(hub.run(rx, Duration::from_millis(50)));
    let addr = t.bound_sockets()[0];
    HubSide { control, task, t, events, addr }
}

impl HubSide {
    async fn offer(&self) -> PairingOffer {
        let (reply, rx) = oneshot::channel();
        self.control
            .send(HubControl::StartPairing { relay_url: None, p2p_hint: None, ttl: Duration::from_secs(300), reply })
            .await
            .unwrap();
        rx.await.unwrap().unwrap()
    }

    async fn revoke(&self, device: birdsong_sync::DeviceId) {
        let (reply, rx) = oneshot::channel();
        self.control.send(HubControl::Revoke { device, reply }).await.unwrap();
        assert!(rx.await.unwrap().unwrap());
    }

    async fn stop(self) {
        drop(self.control);
        self.task.await.unwrap();
        self.t.close().await;
    }
}

struct PhoneSide {
    identity: Identity,
    client: PhoneClient<MemoryReplica, IrohTransport>,
    t: Arc<IrohTransport>,
    events: broadcast::Receiver<TransportEvent>,
}

async fn phone_transport(identity: &Identity, hub_sign: &[u8; 32], hint: Option<&str>) -> Arc<IrohTransport> {
    let t = Arc::new(IrohTransport::start(identity, IrohConfig::loopback()).await.unwrap());
    t.add_peer(hub_sign, hint).unwrap();
    t
}

/// Scans the hub's QR code and pairs over P2P.
async fn pair_phone(hub: &HubSide) -> (PhoneSide, String) {
    let offer = hub.offer().await;
    let scanned = PairingOffer::decode(&offer.encode()).unwrap();
    let hint = scanned.p2p_hint.clone().expect("the offer carries a P2P hint");
    let parsed = P2pHint::decode(&hint).unwrap();
    assert!(parsed.addrs.contains(&hub.addr), "hint {hint} names the hub's socket {}", hub.addr);

    let identity = Identity::generate().unwrap();
    let t = phone_transport(&identity, &scanned.hub.sign, Some(&hint)).await;
    let events = t.subscribe();
    let (link, sas) = pair(&*t, &identity, scanned, "Test iPhone", "ios", WAIT).await.unwrap();
    assert_eq!(link.p2p_hint.as_deref(), Some(hint.as_str()));
    let client = PhoneClient::new(link, MemoryReplica::new(), t.clone(), ReplicaPolicy::default());
    (PhoneSide { identity, client, t, events }, sas)
}

impl PhoneSide {
    /// Runs the phone like `PhoneClient::run` does (Hello on every `Connected`)
    /// until `done` returns true for an event, or `WAIT` passes.
    async fn drive(&mut self, mut done: impl FnMut(&PhoneEvent, &MemoryReplica) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            tokio::select! {
                inbound = self.t.recv() => {
                    let Some(i) = inbound else { return false };
                    if let Ok(events) = self.client.handle_frame(i.from, &i.frame).await {
                        for e in events {
                            if done(&e, self.client.replica()) {
                                return true;
                            }
                        }
                    }
                }
                ev = self.events.recv() => {
                    if let Ok(TransportEvent::State(ConnectionState::Connected)) = ev {
                        let _ = self.client.hello().await;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => return false,
            }
        }
    }

    async fn wait_state(&self, want: ConnectionState) -> bool {
        let deadline = tokio::time::Instant::now() + WAIT;
        while tokio::time::Instant::now() < deadline {
            if self.t.state() == want {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    fn link(&self) -> HubLink {
        self.client.link().clone()
    }
}

fn tempdir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sync-state.json");
    (dir, path)
}

#[test]
fn p2p_mode_is_built() {
    assert!(TransportMode::PeerToPeer.available());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pairing_full_sync_and_command_round_trip() {
    let store = store();
    let (_dir, path) = tempdir();
    let mut hub = hub_up(store.clone(), &path, any_port()).await;
    let (mut phone, sas) = pair_phone(&hub).await;
    match hub.events.recv().await.unwrap() {
        HubEvent::DevicePaired { sas: hub_sas, .. } => assert_eq!(hub_sas, sas),
        other => panic!("unexpected {other:?}"),
    }
    assert!(phone.wait_state(ConnectionState::Connected).await);
    assert!(hub.t.is_connected_to(phone.identity.device_id()));

    // Full sync.
    phone.client.hello().await.unwrap();
    assert!(phone.drive(|e, _| matches!(e, PhoneEvent::Synced { snapshot: true, .. })).await);
    let convs = phone.client.replica().conversations();
    assert_eq!(convs.len(), 1);
    let conv = convs[0].clone();
    assert_eq!(conv.unread_count, 2);
    let bodies: Vec<_> = phone.client.replica().messages(&conv.id).into_iter().map(|m| m.body).collect();
    assert_eq!(bodies, ["hello", "how are you"]);

    // A command round trip; its effect comes back through replication.
    let id = phone.client.send_command(Command::MarkRead { conversation_id: conv.id.clone(), read: true }).await;
    assert!(
        phone
            .drive(|e, _| matches!(e, PhoneEvent::CommandResult { id: i, outcome: CommandOutcome::Done { .. } } if *i == id))
            .await
    );
    assert_eq!(store.conversation_meta(&conv.id).unwrap().unwrap().unread_count, 0);
    let cid = conv.id.clone();
    let read_back = |r: &MemoryReplica| r.conversation(&cid).is_some_and(|c| c.unread_count == 0);
    if !read_back(phone.client.replica()) {
        assert!(phone.drive(|_, r| read_back(r)).await);
    }

    // Live changes are pushed.
    store.ingest("mail", AccountKind::Email, &msg("m3", birdsong_core::now_millis(), "live")).unwrap();
    assert!(phone.drive(|_, r| r.messages(&cid).iter().any(|m| m.body == "live")).await);
    hub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_resumes_after_hub_restart() {
    let store = store();
    let (_dir, path) = tempdir();
    let hub = hub_up(store.clone(), &path, any_port()).await;
    let addr = hub.addr;
    let (mut phone, _) = pair_phone(&hub).await;
    phone.client.hello().await.unwrap();
    assert!(phone.drive(|e, _| matches!(e, PhoneEvent::Synced { snapshot: true, .. })).await);
    let cid = phone.client.replica().conversations()[0].id.clone();

    // The Mac quits. The phone notices and keeps retrying.
    hub.stop().await;
    assert!(phone.wait_state(ConnectionState::Disconnected).await);
    store.ingest("mail", AccountKind::Email, &msg("m-offline", birdsong_core::now_millis(), "while you were away")).unwrap();

    // The Mac starts again on the same port, from its saved state.
    let hub = hub_up(store.clone(), &path, addr).await;
    assert_eq!(hub.t.local_id(), phone.link().id);
    // `Connected` fires again, the phone says Hello and catches up.
    assert!(phone.drive(|_, r| r.messages(&cid).iter().any(|m| m.body == "while you were away")).await);
    assert!(hub.t.is_connected_to(phone.identity.device_id()));

    // And the phone side restarting works too: a new transport, the saved link.
    let link = phone.link();
    let replica = MemoryReplica::new();
    phone.t.close().await;
    let t = phone_transport(&phone.identity, &link.public.sign, link.p2p_hint.as_deref()).await;
    let mut phone2 = PhoneSide {
        identity: phone.identity.clone(),
        events: t.subscribe(),
        client: PhoneClient::new(link, replica, t.clone(), ReplicaPolicy::default()),
        t,
    };
    if phone2.t.state() == ConnectionState::Connected {
        phone2.client.hello().await.unwrap();
    }
    assert!(phone2.drive(|e, _| matches!(e, PhoneEvent::Synced { snapshot: true, .. })).await);
    assert!(phone2.client.replica().messages(&cid).iter().any(|m| m.body == "while you were away"));
    hub.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoked_phone_is_refused() {
    let store = store();
    let (_dir, path) = tempdir();
    let hub = hub_up(store.clone(), &path, any_port()).await;
    let (mut phone, _) = pair_phone(&hub).await;
    phone.client.hello().await.unwrap();
    assert!(phone.drive(|e, _| matches!(e, PhoneEvent::Synced { snapshot: true, .. })).await);
    let pid = phone.identity.device_id();

    hub.revoke(pid).await;
    // The transport sends the queued `revoked` message before it cuts the link.
    assert!(phone.drive(|e, _| matches!(e, PhoneEvent::Revoked)).await);
    assert!(phone.client.is_revoked());
    assert!(!hub.t.is_connected_to(pid));

    // A fresh transport with the old identity reaches the hub but is never let in,
    // even while a pairing slot is open.
    let _offer = hub.offer().await;
    let link = phone.link();
    phone.t.close().await;
    let t = phone_transport(&phone.identity, &link.public.sign, link.p2p_hint.as_deref()).await;
    let mut events = t.subscribe();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_ne!(t.state(), ConnectionState::Connected);
    assert!(!hub.t.is_connected_to(pid));
    assert!(matches!(t.send(link.id, vec![0u8; 100]).await, Err(birdsong_sync::TransportError::NotConnected)));
    let mut saw_connected = false;
    while let Ok(e) = events.try_recv() {
        saw_connected |= e == TransportEvent::State(ConnectionState::Connected);
    }
    assert!(!saw_connected, "a refused phone never reports Connected");
    t.close().await;
    hub.stop().await;
}

/// Transport-level access control without the sync layer on top.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_authorized_peers_exchange_frames() {
    let (ia, ib) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let a = IrohTransport::start(&ia, IrohConfig::loopback()).await.unwrap();
    let b = IrohTransport::start(&ib, IrohConfig::loopback()).await.unwrap();
    let hint = a.hint().encode();
    let mut b_events = b.subscribe();
    b.add_peer(&ia.public().sign, Some(&hint)).unwrap();

    // A has not authorized B, and has no pairing slot open: B is turned away.
    let rejected = tokio::time::timeout(WAIT, async {
        loop {
            if let Ok(TransportEvent::Rejected { .. }) = b_events.recv().await {
                return;
            }
        }
    })
    .await;
    assert!(rejected.is_ok());
    assert_ne!(b.state(), ConnectionState::Connected);
    assert!(b.send(ia.device_id(), vec![1; 10]).await.is_err());

    // Once authorized, frames flow both ways (B retries on its own).
    a.authorize_peer(ib.device_id()).await.unwrap();
    let deadline = tokio::time::Instant::now() + WAIT;
    while b.state() != ConnectionState::Connected {
        assert!(tokio::time::Instant::now() < deadline, "B never connected");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    b.send(ia.device_id(), vec![7; 1000]).await.unwrap();
    let got = tokio::time::timeout(WAIT, a.recv()).await.unwrap().unwrap();
    assert_eq!(got.from, ib.device_id());
    assert_eq!(got.frame, vec![7; 1000]);
    a.send(ib.device_id(), vec![8; 1 << 20]).await.unwrap();
    let got = tokio::time::timeout(WAIT, b.recv()).await.unwrap().unwrap();
    assert_eq!((got.from, got.frame.len()), (ia.device_id(), 1 << 20));
    assert_eq!(a.send(ib.device_id(), vec![0; (1 << 20) + 1]).await, Err(birdsong_sync::TransportError::TooLarge));

    // Revoked: the link is cut and A refuses to send.
    a.revoke_peer(ib.device_id()).await.unwrap();
    let deadline = tokio::time::Instant::now() + WAIT;
    while b.state() == ConnectionState::Connected {
        assert!(tokio::time::Instant::now() < deadline, "B stayed connected");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(matches!(a.send(ib.device_id(), vec![1]).await, Err(birdsong_sync::TransportError::Rejected(_))));
    a.close().await;
    b.close().await;
    assert_eq!(a.state(), ConnectionState::Closed);
    assert!(a.recv().await.is_none());
}
