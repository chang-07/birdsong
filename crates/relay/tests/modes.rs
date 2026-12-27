//! Both sync modes at once, end to end on loopback: a hub listens on a local relay
//! and on iroh (P2P) through `hub_transport`, and two phones pair, one per mode.
//! Public relays, DNS discovery, mDNS and port mapping are off, so nothing leaves
//! the machine.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use ::core::prelude::v1::test;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, AccountKind, IncomingMessage, Store};
use birdsong_relay::{Config, build_state, push, serve_plain};
use birdsong_sync::hub::{Hub, HubConfig, HubControl, HubEvent, HubState, StoreCommandHandler};
use birdsong_sync::replica::{HubLink, MemoryReplica, PhoneClient, PhoneEvent, pair};
use birdsong_sync::transport::p2p::IrohConfig;
use birdsong_sync::transport::relay::RelayConfig;
use birdsong_sync::transport::{TransportOptions, hub_transport, phone_transport};
use birdsong_sync::{
    Command, CommandOutcome, DeviceId, Identity, PairingOffer, ReplicaPolicy, Transport, TransportMode,
};
use tokio::sync::{broadcast, mpsc, oneshot};

const WAIT: Duration = Duration::from_secs(20);

struct NoPush;

#[async_trait]
impl push::WakeNotifier for NoPush {
    async fn wake(&self, _device: DeviceId, _token: &str) -> Result<(), push::WakeError> {
        Ok(())
    }
}

async fn local_relay() -> String {
    let state = build_state(Config { db_path: ":memory:".into(), ..Config::default() }, Arc::new(NoPush)).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_plain(state, listener));
    format!("ws://{addr}")
}

fn options(relay_url: &str) -> TransportOptions {
    let mut relay = RelayConfig::new(relay_url);
    relay.reconnect_min = Duration::from_millis(50);
    relay.reconnect_max = Duration::from_millis(200);
    TransportOptions { relay, p2p: Some(IrohConfig::loopback()) }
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
            participants: vec!["sam@x".into()],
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

struct HubSide {
    control: mpsc::Sender<HubControl>,
    events: broadcast::Receiver<HubEvent>,
    transport: Arc<dyn Transport>,
}

impl HubSide {
    async fn offer(&self, relay_url: &str) -> PairingOffer {
        assert!(!self.transport.prepare_pairing(Duration::from_millis(50)).await, "no relay for iroh in tests");
        let hint = self.transport.pairing_hint();
        assert!(hint.as_deref().is_some_and(|h| h.starts_with("iroh1;")), "{hint:?}");
        let (reply, rx) = oneshot::channel();
        let ask = HubControl::StartPairing { relay_url: Some(relay_url.into()), p2p_hint: hint, ttl: Duration::from_secs(300), reply };
        self.control.send(ask).await.ok().unwrap();
        rx.await.unwrap().unwrap()
    }

    async fn devices(&self) -> Vec<DeviceId> {
        let (reply, rx) = oneshot::channel();
        self.control.send(HubControl::Devices { reply }).await.ok().unwrap();
        rx.await.unwrap().into_iter().map(|d| d.id).collect()
    }

    async fn paired(&mut self) -> String {
        loop {
            match tokio::time::timeout(WAIT, self.events.recv()).await.unwrap().unwrap() {
                HubEvent::DevicePaired { sas, .. } => return sas,
                _ => continue,
            }
        }
    }
}

struct Phone {
    identity: Identity,
    transport: Arc<dyn Transport>,
    link: HubLink,
}

async fn pair_phone(hub: &mut HubSide, mode: TransportMode, relay_url: &str, name: &str) -> Phone {
    let offer = PairingOffer::decode(&hub.offer(relay_url).await.encode()).unwrap();
    let identity = Identity::generate().unwrap();
    let transport = phone_transport(mode, &identity, &offer.hub, offer.p2p_hint.as_deref(), &options(relay_url)).await.unwrap();
    let (link, sas) = pair(&*transport, &identity, offer, name, "ios", WAIT).await.unwrap();
    assert_eq!(hub.paired().await, sas, "both screens show the same code");
    Phone { identity, transport, link }
}

async fn synced(events: &mut broadcast::Receiver<PhoneEvent>, mut done: impl FnMut(&PhoneEvent) -> bool) {
    tokio::time::timeout(WAIT, async {
        loop {
            if done(&events.recv().await.unwrap()) {
                return;
            }
        }
    })
    .await
    .expect("phone event");
}

async fn wait_until(what: &str, mut f: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !f().await {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[test]
fn this_build_has_both_modes() {
    assert!(TransportMode::Relay.available() && TransportMode::PeerToPeer.available());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_hub_serves_a_relay_phone_and_a_peer_to_peer_phone() {
    let relay_url = local_relay().await;
    let store = store();
    let state = HubState::new().unwrap();
    let modes = [TransportMode::Relay, TransportMode::PeerToPeer];
    let transport = hub_transport(&modes, &state.identity, &[], &options(&relay_url)).await.unwrap();
    let handler = Arc::new(StoreCommandHandler::new(store.clone(), None));
    let hub = Hub::new(store.clone(), Arc::new(transport.clone()), handler, state, None, HubConfig::default()).unwrap();
    let events = hub.subscribe();
    let (control, rx) = mpsc::channel(8);
    let hub_task = tokio::spawn(hub.run(rx, Duration::from_millis(50)));
    let mut hub = HubSide { control, events, transport: transport.clone() };

    // One phone per mode pairs from the same kind of QR code.
    let relay_phone = pair_phone(&mut hub, TransportMode::Relay, &relay_url, "Relay iPhone").await;
    let p2p_phone = pair_phone(&mut hub, TransportMode::PeerToPeer, &relay_url, "P2P iPhone").await;
    let (relay_id, p2p_id) = (relay_phone.identity.device_id(), p2p_phone.identity.device_id());
    assert_eq!(hub.devices().await.len(), 2);
    // The hub knows which mode each phone came in.
    assert_eq!(transport.peer_mode(relay_id), Some(TransportMode::Relay));
    assert_eq!(transport.peer_mode(p2p_id), Some(TransportMode::PeerToPeer));

    // Both get a full snapshot.
    let mut streams = Vec::new();
    let mut tasks = Vec::new();
    for p in [&relay_phone, &p2p_phone] {
        let client = PhoneClient::new(p.link.clone(), MemoryReplica::new(), Arc::new(p.transport.clone()), ReplicaPolicy::default());
        streams.push(client.subscribe());
        // `run` sends Hello when the transport is (or becomes) connected.
        tasks.push(tokio::spawn(client.run()));
    }
    for ev in &mut streams {
        synced(ev, |e| matches!(e, PhoneEvent::Synced { snapshot: true, .. })).await;
    }

    // A live change on the Mac reaches both phones.
    let conv = store.recent_conversation_ids(0, 1).unwrap()[0].clone();
    store.set_muted(&conv, true).unwrap();
    for ev in &mut streams {
        synced(ev, |e| matches!(e, PhoneEvent::Synced { snapshot: false, records, .. } if *records > 0)).await;
    }

    // The P2P phone's tasks end; a fresh client sends a command and says goodbye.
    for t in tasks {
        t.abort();
    }
    let mut p2p = PhoneClient::new(p2p_phone.link.clone(), MemoryReplica::new(), Arc::new(p2p_phone.transport.clone()), ReplicaPolicy::default());
    let mut p2p_events = p2p.subscribe();
    let id = p2p.send_command(Command::MarkRead { conversation_id: conv.clone(), read: true }).await;
    let reader = tokio::spawn(p2p.run());
    synced(&mut p2p_events, |e| matches!(e, PhoneEvent::CommandResult { id: got, outcome: CommandOutcome::Done { .. } } if *got == id)).await;
    assert_eq!(store.conversation_meta(&conv).unwrap().unwrap().unread_count, 0);
    reader.abort();
    let mut p2p = PhoneClient::new(p2p_phone.link.clone(), MemoryReplica::new(), Arc::new(p2p_phone.transport.clone()), ReplicaPolicy::default());
    p2p.goodbye().await.unwrap();
    wait_until("the hub to forget the P2P phone", async || hub.devices().await == vec![relay_id]).await;

    // Cancel closes the next offer at once: a phone that scans it gets no answer.
    let offer = PairingOffer::decode(&hub.offer(&relay_url).await.encode()).unwrap();
    hub.control.send(HubControl::CancelPairing).await.ok().unwrap();
    let late = Identity::generate().unwrap();
    let late_t = phone_transport(TransportMode::Relay, &late, &offer.hub, None, &options(&relay_url)).await.unwrap();
    assert!(pair(&*late_t, &late, offer, "Late iPhone", "ios", Duration::from_secs(2)).await.is_err());
    assert_eq!(hub.devices().await, vec![relay_id]);

    late_t.close().await;
    relay_phone.transport.close().await;
    p2p_phone.transport.close().await;
    drop(hub.control);
    let _ = tokio::time::timeout(WAIT, hub_task).await;
    transport.close().await;
}
