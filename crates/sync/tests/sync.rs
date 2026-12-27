//! End-to-end tests of pairing, replication and commands over the in-memory transport.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, AccountKind, Draft, IncomingMessage, OutboxStatus, Store};
use birdsong_sync::frame::FrameHeader;
use birdsong_sync::hub::{CommandHandler, DeviceInfo, Dispatcher, Hub, HubConfig, HubEvent, HubState, StoreCommandHandler};
use birdsong_sync::pairing::PhonePairing;
use birdsong_sync::protocol::{CommandError, SyncMessage};
use birdsong_sync::replica::{HubLink, MemoryReplica, PhoneClient, PhoneEvent, ReplicaStore};
use birdsong_sync::transport::memory::{MemoryNetwork, MemoryTransport};
use birdsong_sync::{Command, CommandOutcome, Identity, ReplicaPolicy, Transport};

const DAY: i64 = 86_400_000;

fn now() -> i64 {
    birdsong_core::now_millis()
}

fn incoming(id: &str, thread: &str, at: i64, body: &str) -> IncomingMessage {
    IncomingMessage {
        external_id: id.into(),
        thread_key: thread.into(),
        thread_title: format!("Thread {thread}"),
        participants: vec!["sam@x.test".into()],
        sender_name: "Sam".into(),
        sender_handle: "sam@x.test".into(),
        sent_at: at,
        body: body.into(),
        ..Default::default()
    }
}

fn store() -> Arc<Store> {
    let s = Store::in_memory().unwrap();
    for (id, kind) in [("mail", AccountKind::Email), ("mx", AccountKind::Matrix)] {
        s.upsert_account(&Account {
            id: id.into(),
            kind,
            label: id.to_uppercase(),
            self_handle: format!("me@{id}"),
            color_hex: "#123456".into(),
        })
        .unwrap();
    }
    let t = now();
    s.ingest("mail", AccountKind::Email, &incoming("m1", "t1", t - 3 * DAY, "hello")).unwrap();
    s.ingest("mail", AccountKind::Email, &incoming("m2", "t1", t - 2 * DAY, "how are you")).unwrap();
    s.ingest("mx", AccountKind::Matrix, &incoming("x1", "room", t - DAY, "matrix hi")).unwrap();
    // Too old for the default 30-day policy.
    s.ingest("mail", AccountKind::Email, &incoming("old", "ancient", t - 90 * DAY, "long ago")).unwrap();
    Arc::new(s)
}

type Phone = PhoneClient<MemoryReplica, MemoryTransport>;

struct World {
    net: MemoryNetwork,
    store: Arc<Store>,
    hub: Hub<MemoryTransport>,
    hub_t: Arc<MemoryTransport>,
    hub_events: tokio::sync::broadcast::Receiver<HubEvent>,
}

fn world_with(store: Arc<Store>, handler: Option<Arc<dyn CommandHandler>>, state: Option<HubState>) -> World {
    world_saved(store, handler, state, None)
}

fn world_saved(
    store: Arc<Store>,
    handler: Option<Arc<dyn CommandHandler>>,
    state: Option<HubState>,
    state_path: Option<std::path::PathBuf>,
) -> World {
    let net = MemoryNetwork::new();
    let state = state.unwrap_or_else(|| HubState::new().unwrap());
    let hub_t = Arc::new(net.connect(state.identity.device_id()));
    let handler = handler.unwrap_or_else(|| Arc::new(StoreCommandHandler::new(store.clone(), None)));
    let hub = Hub::new(
        store.clone(),
        hub_t.clone(),
        handler,
        state,
        state_path,
        HubConfig { name: "Test Mac".into(), ..Default::default() },
    )
    .unwrap();
    let hub_events = hub.subscribe();
    World { net, store, hub, hub_t, hub_events }
}

fn world() -> World {
    world_with(store(), None, None)
}

struct PhoneSide {
    client: Phone,
    t: Arc<MemoryTransport>,
    identity: Identity,
    sas: String,
}

impl World {
    async fn pair(&mut self, name: &str) -> PhoneSide {
        self.pair_with_policy(name, ReplicaPolicy::default()).await
    }

    async fn pair_with_policy(&mut self, name: &str, policy: ReplicaPolicy) -> PhoneSide {
        let offer = self.hub.start_pairing(Some("wss://relay.test".into()), None, Duration::from_secs(300)).await.unwrap();
        // The phone only ever sees the QR text.
        let scanned = birdsong_sync::PairingOffer::decode(&offer.encode()).unwrap();
        let identity = Identity::generate().unwrap();
        let t = Arc::new(self.net.connect(identity.device_id()));
        let slot = scanned.slot().unwrap();
        let hub_id = scanned.hub.device_id();
        let (pairing, request) = PhonePairing::start(scanned, &identity, name, "ios").unwrap();
        t.send_pairing(hub_id, &slot, request).await.unwrap();
        let inbound = self.hub_t.try_recv().expect("hub got pair request");
        self.hub.handle_frame(inbound.from, &inbound.frame).await.unwrap();
        let accept = t.try_recv().expect("phone got pair accept");
        let paired = pairing.finish(&accept.frame).unwrap();
        let sas = paired.sas.clone();
        let link: HubLink = serde_json::from_value(serde_json::json!({
            "id": paired.id,
            "public": paired.public,
            "name": paired.name,
            "relay_url": paired.relay_url,
            "p2p_hint": paired.p2p_hint,
            "paired_at": 0,
            "channel": paired.channel,
        }))
        .unwrap();
        let client = PhoneClient::new(link, MemoryReplica::new(), t.clone(), policy);
        PhoneSide { client, t, identity, sas }
    }

    /// Delivers frames back and forth and pumps the hub until nothing moves.
    async fn settle(&mut self, phones: &mut [&mut PhoneSide]) -> Vec<PhoneEvent> {
        let mut events = Vec::new();
        for _ in 0..1000 {
            let mut moved = false;
            while let Some(i) = self.hub_t.try_recv() {
                self.hub.handle_frame(i.from, &i.frame).await.unwrap();
                moved = true;
            }
            for p in phones.iter_mut() {
                while let Some(i) = p.t.try_recv() {
                    match p.client.handle_frame(i.from, &i.frame).await {
                        Ok(ev) => events.extend(ev),
                        Err(e) => eprintln!("phone dropped a frame: {e}"),
                    }
                    moved = true;
                }
            }
            if !moved {
                self.hub.pump().await.unwrap();
                if self.hub_t.queued() == 0 && phones.iter().all(|p| p.t.queued() == 0) {
                    return events;
                }
            }
        }
        panic!("did not settle");
    }

    fn rejected(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(e) = self.hub_events.try_recv() {
            if let HubEvent::FrameRejected { reason, .. } = e {
                out.push(reason);
            }
        }
        out
    }
}

fn synced_snapshot(events: &[PhoneEvent]) -> bool {
    events.iter().any(|e| matches!(e, PhoneEvent::Synced { snapshot: true, .. }))
}

#[tokio::test]
async fn pairing_registers_device_and_codes_match() {
    let mut w = world();
    let mut events = w.hub.subscribe();
    let phone = w.pair("Chang's iPhone").await;
    let devices = w.hub.devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "Chang's iPhone");
    assert_eq!(devices[0].id, phone.identity.device_id());
    match events.try_recv().unwrap() {
        HubEvent::DevicePaired { sas, .. } => assert_eq!(sas, phone.sas),
        other => panic!("unexpected {other:?}"),
    }
    assert!(w.net.authorized(w.hub.device_id(), phone.identity.device_id()));
}

#[tokio::test]
async fn pair_request_without_slot_or_offer_is_refused() {
    let mut w = world();
    let offer = w.hub.start_pairing(None, None, Duration::from_secs(60)).await.unwrap();
    let stranger = Identity::generate().unwrap();
    let t = w.net.connect(stranger.device_id());
    // A made-up offer with a different secret: right hub, wrong key.
    let mut fake = offer.clone();
    fake.secret = [7u8; 32];
    let (_, req) = PhonePairing::start(fake.clone(), &stranger, "x", "ios").unwrap();
    // Without the real slot token the transport refuses it outright.
    assert!(t.send_pairing(offer.hub.device_id(), &fake.slot().unwrap(), req.clone()).await.is_err());
    // Delivered anyway (malicious relay): the hub ignores it.
    w.net.inject(stranger.device_id(), w.hub.device_id(), req);
    let i = w.hub_t.try_recv().unwrap();
    w.hub.handle_frame(i.from, &i.frame).await.unwrap();
    assert!(w.hub.devices().is_empty());
    assert!(!w.rejected().is_empty());
}

#[tokio::test]
async fn full_snapshot_respects_policy() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    let events = w.settle(&mut [&mut phone]).await;
    assert!(synced_snapshot(&events));
    let r = phone.client.replica();
    assert_eq!(r.accounts().len(), 2);
    let convs = r.conversations();
    assert_eq!(convs.len(), 2, "the 90-day-old thread is left out");
    assert_eq!(convs[0].title, "Thread room");
    let t1 = convs.iter().find(|c| c.title == "Thread t1").unwrap();
    assert_eq!(t1.unread_count, 2);
    let msgs = r.messages(&t1.id);
    assert_eq!(msgs.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), ["hello", "how are you"]);
    assert!(r.cursor().is_some());
    assert_eq!(r.cursor().unwrap().seq, w.store.change_log_state().unwrap().unwrap().latest);
}

#[tokio::test]
async fn snapshot_limits_messages_per_conversation_and_body_size() {
    let mut w = world();
    let t = now();
    for i in 0..30 {
        w.store.ingest("mail", AccountKind::Email, &incoming(&format!("b{i}"), "busy", t - 1000 + i, &"x".repeat(100))).unwrap();
    }
    let policy = ReplicaPolicy { max_messages_per_conversation: 10, max_body_bytes: 20, ..Default::default() };
    let mut phone = w.pair_with_policy("p", policy).await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    let r = phone.client.replica();
    let busy = r.conversations().into_iter().find(|c| c.title == "Thread busy").unwrap();
    let msgs = r.messages(&busy.id);
    assert_eq!(msgs.len(), 10);
    assert!(msgs.iter().all(|m| m.body.len() == 20 && m.truncated));
}

#[tokio::test]
async fn large_snapshot_spans_many_batches() {
    let mut w = world();
    let t = now();
    for c in 0..40 {
        let batch: Vec<_> =
            (0..20).map(|i| incoming(&format!("c{c}m{i}"), &format!("chat{c}"), t - 5000 + i, &"y".repeat(800))).collect();
        w.store.ingest_batch("mx", AccountKind::Matrix, &batch).unwrap();
    }
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    let events = w.settle(&mut [&mut phone]).await;
    assert!(synced_snapshot(&events));
    assert_eq!(phone.client.replica().conversations().len(), 42);
    let n: usize = phone.client.replica().conversations().iter().map(|c| phone.client.replica().messages(&c.id).len()).sum();
    assert_eq!(n, 40 * 20 + 3);
}

#[tokio::test]
async fn incremental_changes_flow_after_snapshot() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    let t1 = phone.client.replica().conversations().into_iter().find(|c| c.title == "Thread t1").unwrap();

    w.store.ingest("mail", AccountKind::Email, &incoming("m3", "t1", now(), "new one")).unwrap();
    let events = w.settle(&mut [&mut phone]).await;
    assert!(events.iter().any(|e| matches!(e, PhoneEvent::Synced { snapshot: false, .. })));
    assert_eq!(phone.client.replica().messages(&t1.id).len(), 3);
    assert_eq!(phone.client.replica().conversation(&t1.id).unwrap().unread_count, 3);

    // Read state on the Mac reaches the phone.
    w.store.mark_read(&t1.id, true).unwrap();
    w.settle(&mut [&mut phone]).await;
    assert!(phone.client.replica().messages(&t1.id).iter().all(|m| m.read));
    assert_eq!(phone.client.replica().conversation(&t1.id).unwrap().unread_count, 0);

    // Deletes and drafts.
    w.store.remove_message("mail", "m1").unwrap();
    let draft = w
        .store
        .enqueue_draft(&Draft {
            account_id: "mail".into(),
            conversation_id: t1.id.clone(),
            conversation_title: t1.title.clone(),
            body: "draft reply".into(),
            created_by: "agent".into(),
            ..Default::default()
        })
        .unwrap();
    w.settle(&mut [&mut phone]).await;
    let r = phone.client.replica();
    assert_eq!(r.messages(&t1.id).len(), 2);
    assert_eq!(r.drafts().len(), 1);
    assert_eq!(r.drafts()[0].status, "pending");
    w.store.reject_draft(&draft.id, "me").unwrap();
    w.settle(&mut [&mut phone]).await;
    assert_eq!(phone.client.replica().drafts()[0].status, "rejected");
    // Changes arrive in order and the phone's cursor matches the log.
    assert_eq!(phone.client.replica().cursor().unwrap().seq, w.store.change_log_state().unwrap().unwrap().latest);
}

#[tokio::test]
async fn reconnect_resumes_without_snapshot() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;

    // Phone goes away; the Mac keeps changing.
    w.net.set_online(phone.identity.device_id(), false);
    w.store.ingest("mx", AccountKind::Matrix, &incoming("x2", "room", now(), "while away")).unwrap();
    w.hub.pump().await.unwrap();
    // Phone restarts: new client, same link and replica.
    let replica = phone.client.replica().clone();
    let link = phone.client.link().clone();
    w.net.set_online(phone.identity.device_id(), true);
    // Frames queued while offline are stale for the new client; drain them first.
    while phone.t.try_recv().is_some() {}
    phone.client = PhoneClient::new(link, replica, phone.t.clone(), ReplicaPolicy::default());
    phone.client.hello().await.unwrap();
    let events = w.settle(&mut [&mut phone]).await;
    assert!(!synced_snapshot(&events), "resume must be incremental: {events:?}");
    let room = phone.client.replica().conversations().into_iter().find(|c| c.title == "Thread room").unwrap();
    assert_eq!(phone.client.replica().messages(&room.id).len(), 2);
}

#[tokio::test]
async fn hub_restart_keeps_devices_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sync.json");
    let store = store();
    let state = HubState::load_or_create(&path).unwrap();
    let mut w = world_with(store.clone(), None, Some(state));
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    w.hub.state().save(&path).unwrap();

    // New hub process, same store and saved state.
    let saved = HubState::load_or_create(&path).unwrap();
    assert_eq!(saved.devices.len(), 1);
    let hub_t = Arc::new(w.net.connect(saved.identity.device_id()));
    let mut hub = Hub::new(
        store.clone(),
        hub_t.clone(),
        Arc::new(StoreCommandHandler::new(store.clone(), None)),
        saved,
        Some(path),
        HubConfig::default(),
    )
    .unwrap();
    w.hub_events = hub.subscribe();
    std::mem::swap(&mut w.hub, &mut hub);
    w.hub_t = hub_t;
    store.ingest("mail", AccountKind::Email, &incoming("m9", "t1", now(), "after restart")).unwrap();
    phone.client.hello().await.unwrap();
    let events = w.settle(&mut [&mut phone]).await;
    assert!(!synced_snapshot(&events));
    assert!(phone.client.replica().conversations().iter().any(|c| phone
        .client
        .replica()
        .messages(&c.id)
        .iter()
        .any(|m| m.body == "after restart")));
}

#[tokio::test]
async fn lost_batch_is_recovered() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    w.store.ingest("mx", AccountKind::Matrix, &incoming("x5", "room", now(), "first")).unwrap();
    w.net.drop_next(1);
    w.hub.pump().await.unwrap();
    w.store.ingest("mx", AccountKind::Matrix, &incoming("x6", "room", now(), "second")).unwrap();
    w.settle(&mut [&mut phone]).await;
    let room = phone.client.replica().conversations().into_iter().find(|c| c.title == "Thread room").unwrap();
    let bodies: Vec<_> = phone.client.replica().messages(&room.id).into_iter().map(|m| m.body).collect();
    assert!(bodies.contains(&"first".to_string()), "{bodies:?}");
    assert!(bodies.contains(&"second".to_string()));
}

#[tokio::test]
async fn stale_cursor_gets_snapshot() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    // A cursor from another epoch (for example a restored backup of the Mac).
    let mut replica = MemoryReplica::new();
    replica
        .apply_changes(&[], &birdsong_sync::Cursor { epoch: "other".into(), seq: 3 })
        .unwrap();
    phone.client = PhoneClient::new(phone.client.link().clone(), replica, phone.t.clone(), ReplicaPolicy::default());
    phone.client.hello().await.unwrap();
    let events = w.settle(&mut [&mut phone]).await;
    assert!(synced_snapshot(&events));
    assert_eq!(phone.client.replica().cursor().unwrap().epoch, w.store.change_log_state().unwrap().unwrap().epoch);
}

#[tokio::test]
async fn compaction_follows_acks_and_old_cursors_resnapshot() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    let old_cursor = phone.client.replica().cursor().unwrap();
    w.store.ingest("mx", AccountKind::Matrix, &incoming("x7", "room", now(), "a")).unwrap();
    w.settle(&mut [&mut phone]).await;
    assert!(w.hub.compact().unwrap() > 0);
    let log = w.store.change_log_state().unwrap().unwrap();
    assert_eq!(log.floor, phone.client.replica().cursor().unwrap().seq);
    // Another phone still at the old cursor is below the floor now.
    let mut replica = MemoryReplica::new();
    replica.apply_changes(&[], &old_cursor).unwrap();
    phone.client = PhoneClient::new(phone.client.link().clone(), replica, phone.t.clone(), ReplicaPolicy::default());
    phone.client.hello().await.unwrap();
    assert!(synced_snapshot(&w.settle(&mut [&mut phone]).await));
}

struct Counting {
    inner: StoreCommandHandler,
    calls: AtomicUsize,
}

#[async_trait]
impl CommandHandler for Counting {
    async fn handle(&self, device: &DeviceInfo, command: &Command) -> CommandOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.handle(device, command).await
    }
}

struct FakeSender {
    store: Arc<Store>,
}

#[async_trait]
impl Dispatcher for FakeSender {
    async fn send_approved(&self, outbox_id: &str, _approver: &str) -> Result<(), String> {
        self.store.set_outbox_status(outbox_id, OutboxStatus::Sent, None).map_err(|e| e.to_string())
    }
}

#[tokio::test]
async fn command_round_trip_is_idempotent() {
    let store = store();
    let handler = Arc::new(Counting {
        inner: StoreCommandHandler::new(store.clone(), Some(Arc::new(FakeSender { store: store.clone() }))),
        calls: AtomicUsize::new(0),
    });
    let mut w = world_with(store.clone(), Some(handler.clone()), None);
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    let t1 = phone.client.replica().conversations().into_iter().find(|c| c.title == "Thread t1").unwrap();

    let id = phone.client.send_command(Command::MarkRead { conversation_id: t1.id.clone(), read: true }).await;
    assert_eq!(phone.client.pending_commands(), 1);
    let events = w.settle(&mut [&mut phone]).await;
    assert!(events.iter().any(|e| matches!(e, PhoneEvent::CommandResult { id: i, outcome: CommandOutcome::Done { .. } } if *i == id)));
    assert_eq!(phone.client.pending_commands(), 0);
    assert_eq!(store.conversation_meta(&t1.id).unwrap().unwrap().unread_count, 0);
    // The read state comes back through replication.
    assert_eq!(phone.client.replica().conversation(&t1.id).unwrap().unread_count, 0);
    assert_eq!(handler.calls.load(Ordering::SeqCst), 1);

    phone.client.send_command(Command::Archive { conversation_id: t1.id.clone(), archived: true }).await;
    w.settle(&mut [&mut phone]).await;
    assert!(store.conversation_meta(&t1.id).unwrap().unwrap().archived);
    assert!(phone.client.replica().conversation(&t1.id).unwrap().archived);
    assert_eq!(handler.calls.load(Ordering::SeqCst), 2);

    // Send a message: queued as a phone draft and dispatched.
    phone.client.send_command(Command::SendMessage { conversation_id: t1.id.clone(), body: "from phone".into() }).await;
    w.settle(&mut [&mut phone]).await;
    let sent = store.outbox(Some(OutboxStatus::Sent)).unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body, "from phone");
    assert_eq!(sent[0].created_by, "phone:p");
    assert!(phone.client.replica().drafts().iter().any(|d| d.body == "from phone" && d.status == "sent"));

    // Unknown conversation fails cleanly.
    let bad = phone.client.send_command(Command::Mute { conversation_id: "nope".into(), muted: true }).await;
    let events = w.settle(&mut [&mut phone]).await;
    assert!(events.iter().any(|e| matches!(e,
        PhoneEvent::CommandResult { id, outcome: CommandOutcome::Failed { code: CommandError::NotFound, .. } } if *id == bad)));
}

#[tokio::test]
async fn duplicate_command_frames_run_once() {
    let store = store();
    let handler =
        Arc::new(Counting { inner: StoreCommandHandler::new(store.clone(), None), calls: AtomicUsize::new(0) });
    let mut w = world_with(store.clone(), Some(handler.clone()), None);
    let mut phone = w.pair("p").await;
    let t1 = store.recent_conversation_ids(0, 10).unwrap()[0].clone();
    phone.client.send_command(Command::Mute { conversation_id: t1.clone(), muted: true }).await;
    // The result is lost on the way back; the phone resends on reconnect.
    let cmd = w.hub_t.try_recv().unwrap();
    w.net.drop_next(1);
    w.hub.handle_frame(cmd.from, &cmd.frame).await.unwrap();
    assert_eq!(phone.client.pending_commands(), 1);
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    assert_eq!(phone.client.pending_commands(), 0);
    assert_eq!(handler.calls.load(Ordering::SeqCst), 1, "the hub ran the command once");
    assert!(store.conversation_meta(&t1).unwrap().unwrap().muted);
}

/// Counts sends and never finishes them: the Mac "crashes" in the middle of a send.
struct StuckSender {
    calls: Arc<AtomicUsize>,
    started: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Dispatcher for StuckSender {
    async fn send_approved(&self, _outbox_id: &str, _approver: &str) -> Result<(), String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        std::future::pending::<()>().await;
        Ok(())
    }
}

#[tokio::test]
async fn a_send_cut_off_by_a_crash_is_reported_unknown_and_not_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.json");
    let store = store();
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let stuck = Arc::new(StuckSender { calls: calls.clone(), started: started.clone() });
    let handler: Arc<dyn CommandHandler> = Arc::new(StoreCommandHandler::new(store.clone(), Some(stuck)));
    let state = HubState::new().unwrap();
    state.save(&path).unwrap();
    let mut w = world_saved(store.clone(), Some(handler), Some(state), Some(path.clone()));
    let mut phone = w.pair("p").await;
    let conv = store.recent_conversation_ids(0, 10).unwrap()[0].clone();
    let id = phone.client.send_command(Command::SendMessage { conversation_id: conv.clone(), body: "once".into() }).await;
    let frame = w.hub_t.try_recv().unwrap();

    // Run the command until the send starts, then stop the hub without saving a result.
    let mut hub = w.hub;
    let task = tokio::spawn(async move {
        let _ = hub.handle_frame(frame.from, &frame.frame).await;
    });
    started.notified().await;
    task.abort();
    let _ = task.await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Restart from the saved state. The phone retries the command on its next Hello.
    let saved = HubState::load_or_create(&path).unwrap();
    let after = Arc::new(Counting {
        inner: StoreCommandHandler::new(store.clone(), Some(Arc::new(FakeSender { store: store.clone() }))),
        calls: AtomicUsize::new(0),
    });
    w.hub = Hub::new(store.clone(), w.hub_t.clone(), after.clone(), saved, Some(path.clone()), HubConfig::default()).unwrap();
    phone.client.hello().await.unwrap();
    let events = w.settle(&mut [&mut phone]).await;
    assert!(events.iter().any(|e| matches!(e,
        PhoneEvent::CommandResult { id: i, outcome: CommandOutcome::Failed { code: CommandError::OutcomeUnknown, .. } } if *i == id)));
    assert_eq!(after.calls.load(Ordering::SeqCst), 0, "the send did not run again");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(store.outbox(Some(OutboxStatus::Sent)).unwrap().is_empty());
    assert_eq!(phone.client.pending_commands(), 0);

    // A later command runs normally, and the saved state has no command left in progress.
    phone.client.send_command(Command::Mute { conversation_id: conv.clone(), muted: true }).await;
    w.settle(&mut [&mut phone]).await;
    assert_eq!(after.calls.load(Ordering::SeqCst), 1);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("in_progress"));
}

#[tokio::test]
async fn approve_and_discard_drafts() {
    let store = store();
    let handler = Arc::new(StoreCommandHandler::new(store.clone(), Some(Arc::new(FakeSender { store: store.clone() }))));
    let mut w = world_with(store.clone(), Some(handler), None);
    let conv = store.recent_conversation_ids(0, 10).unwrap()[0].clone();
    let mk = |body: &str| {
        store
            .enqueue_draft(&Draft { account_id: "mail".into(), conversation_id: conv.clone(), body: body.into(), ..Default::default() })
            .unwrap()
    };
    let (a, b) = (mk("one"), mk("two"));
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    assert_eq!(phone.client.replica().drafts().len(), 2);
    phone.client.send_command(Command::ApproveDraft { draft_id: a.id.clone(), edited_body: Some("one!".into()) }).await;
    phone.client.send_command(Command::DiscardDraft { draft_id: b.id.clone() }).await;
    w.settle(&mut [&mut phone]).await;
    let a2 = store.outbox_item(&a.id).unwrap().unwrap();
    assert_eq!((a2.status, a2.body.as_str()), (OutboxStatus::Sent, "one!"));
    assert_eq!(store.outbox_item(&b.id).unwrap().unwrap().status, OutboxStatus::Rejected);
    // Approving again fails: it is no longer pending.
    let again = phone.client.send_command(Command::ApproveDraft { draft_id: a.id.clone(), edited_body: None }).await;
    let events = w.settle(&mut [&mut phone]).await;
    assert!(events.iter().any(|e| matches!(e,
        PhoneEvent::CommandResult { id, outcome: CommandOutcome::Failed { code: CommandError::InvalidState, .. } } if *id == again)));
}

#[tokio::test]
async fn send_without_dispatcher_is_unsupported() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    let conv = w.store.recent_conversation_ids(0, 10).unwrap()[0].clone();
    let id = phone.client.send_command(Command::SendMessage { conversation_id: conv, body: "x".into() }).await;
    let events = w.settle(&mut [&mut phone]).await;
    assert!(events.iter().any(|e| matches!(e,
        PhoneEvent::CommandResult { id: i, outcome: CommandOutcome::Failed { code: CommandError::Unsupported, .. } } if *i == id)));
    assert!(w.store.outbox(None).unwrap().is_empty(), "nothing is queued");
}

#[tokio::test]
async fn revoked_device_is_rejected() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    let mut other = w.pair("other").await;
    phone.client.hello().await.unwrap();
    other.client.hello().await.unwrap();
    w.settle(&mut [&mut phone, &mut other]).await;
    assert!(!phone.client.replica().is_empty());

    let id = phone.identity.device_id();
    assert!(w.hub.revoke(id).await.unwrap());
    let events = w.settle(&mut [&mut phone, &mut other]).await;
    assert!(events.contains(&PhoneEvent::Revoked));
    assert!(phone.client.is_revoked());
    assert!(phone.client.replica().is_empty(), "the phone wipes its replica");
    assert_eq!(w.hub.devices().len(), 1);
    assert!(!w.net.authorized(w.hub.device_id(), id));
    w.rejected();

    // The transport refuses it…
    let conv = w.store.recent_conversation_ids(0, 10).unwrap()[0].clone();
    // …and a malicious relay delivering its frames anyway gets nowhere.
    let mut attacker = PhoneClient::new(phone.client.link().clone(), MemoryReplica::new(), phone.t.clone(), ReplicaPolicy::default());
    attacker.send_command(Command::Archive { conversation_id: conv.clone(), archived: true }).await;
    assert!(w.hub_t.try_recv().is_none(), "transport refused the frame");
    // Build a valid frame by hand with the old link and inject it.
    let frame = seal_with(&mut attacker, &SyncMessage::Command {
        id: "evil".into(),
        issued_at: now(),
        command: Command::Archive { conversation_id: conv.clone(), archived: true },
    });
    w.net.inject(id, w.hub.device_id(), frame);
    let i = w.hub_t.try_recv().unwrap();
    w.hub.handle_frame(i.from, &i.frame).await.unwrap();
    assert!(w.rejected().iter().any(|r| r.contains("unknown or revoked")));
    assert!(!w.store.conversation_meta(&conv).unwrap().unwrap().archived);

    // The other phone still syncs.
    w.store.ingest("mx", AccountKind::Matrix, &incoming("x8", "room", now(), "still here")).unwrap();
    let events = w.settle(&mut [&mut other]).await;
    assert!(events.iter().any(|e| matches!(e, PhoneEvent::Synced { .. })));
}

#[tokio::test]
async fn goodbye_from_a_phone_makes_the_hub_forget_it() {
    let mut w = world();
    let mut events = w.hub.subscribe();
    let mut phone = w.pair("p").await;
    let mut other = w.pair("other").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone, &mut other]).await;
    let id = phone.identity.device_id();
    phone.client.goodbye().await.unwrap();
    w.settle(&mut [&mut phone, &mut other]).await;
    assert_eq!(w.hub.devices().len(), 1, "only the other phone is left");
    assert!(!w.net.authorized(w.hub.device_id(), id));
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|e| e == HubEvent::DeviceRevoked(id)));
    // A revoked client says nothing more.
    assert!(phone.client.is_revoked());
    phone.client.goodbye().await.unwrap();
    assert!(w.hub_t.try_recv().is_none());
}

#[tokio::test]
async fn a_cancelled_offer_pairs_nobody() {
    let mut w = world();
    let offer = w.hub.start_pairing(None, None, Duration::from_secs(60)).await.unwrap();
    w.hub.cancel_pairing().await;
    let phone = Identity::generate().unwrap();
    let t = w.net.connect(phone.device_id());
    let (_, req) = PhonePairing::start(offer.clone(), &phone, "late", "ios").unwrap();
    // The memory transport still carries it (like a relay whose slot has not expired)…
    t.send_pairing(offer.hub.device_id(), &offer.slot().unwrap(), req).await.unwrap();
    let i = w.hub_t.try_recv().unwrap();
    w.hub.handle_frame(i.from, &i.frame).await.unwrap();
    // …but the hub has no offer for it any more.
    assert!(w.hub.devices().is_empty());
    assert!(w.rejected().iter().any(|r| r.contains("no open offer")));
    // A new offer works again.
    let _ = w.pair("next").await;
    assert_eq!(w.hub.devices().len(), 1);
}

/// Seals a message with a copy of a client's link keys.
fn seal_with(client: &mut Phone, msg: &SyncMessage) -> Vec<u8> {
    let mut channel = client.link().channel_for_tests();
    channel.seal(&msg.to_bytes().unwrap()).unwrap()
}

#[tokio::test]
async fn tampered_frames_are_rejected() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    let conv = w.store.recent_conversation_ids(0, 10).unwrap()[0].clone();

    // Flip one ciphertext bit on everything in flight.
    w.net.tamper(|f| {
        if let Some(b) = f.last_mut() {
            *b ^= 1;
        }
    });
    phone.client.send_command(Command::Archive { conversation_id: conv.clone(), archived: true }).await;
    let i = w.hub_t.try_recv().unwrap();
    w.hub.handle_frame(i.from, &i.frame).await.unwrap();
    assert!(w.rejected().iter().any(|r| r.contains("authentication failed")));
    assert!(!w.store.conversation_meta(&conv).unwrap().unwrap().archived);

    // Hub → phone: the phone refuses a tampered batch.
    w.store.ingest("mx", AccountKind::Matrix, &incoming("x9", "room", now(), "tampered?")).unwrap();
    w.hub.pump().await.unwrap();
    let i = phone.t.try_recv().unwrap();
    assert!(phone.client.handle_frame(i.from, &i.frame).await.is_err());
    // Header tampering (recipient rewritten) also fails.
    w.net.tamper(|f| {
        if let Some(b) = f.get_mut(20) {
            *b ^= 0xff;
        }
    });
    w.store.ingest("mx", AccountKind::Matrix, &incoming("x10", "room", now(), "again")).unwrap();
    phone.client.hello().await.unwrap();
    let i = w.hub_t.try_recv().unwrap();
    w.hub.handle_frame(i.from, &i.frame).await.unwrap();
    assert!(!w.rejected().is_empty());

    // Once the network is honest again everything catches up.
    w.net.clear_tamper();
    phone.client.hello().await.unwrap();
    w.settle(&mut [&mut phone]).await;
    let room = phone.client.replica().conversations().into_iter().find(|c| c.title == "Thread room").unwrap();
    assert!(phone.client.replica().messages(&room.id).iter().any(|m| m.body == "again"));
    // The tampered command was dropped; the phone kept it pending and its retry ran.
    assert_eq!(phone.client.pending_commands(), 0);
    assert!(w.store.conversation_meta(&conv).unwrap().unwrap().archived);
}

#[tokio::test]
async fn replayed_frames_are_rejected() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    let conv = w.store.recent_conversation_ids(0, 10).unwrap()[0].clone();
    phone.client.send_command(Command::Archive { conversation_id: conv.clone(), archived: true }).await;
    let i = w.hub_t.try_recv().unwrap();
    w.hub.handle_frame(i.from, &i.frame).await.unwrap();
    w.store.set_archived(&conv, false).unwrap();
    w.hub.handle_frame(i.from, &i.frame).await.unwrap();
    assert!(w.rejected().iter().any(|r| r.contains("replayed")));
    assert!(!w.store.conversation_meta(&conv).unwrap().unwrap().archived);
}

#[tokio::test]
async fn unsupported_version_gets_error() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    let hello = SyncMessage::Hello { proto: 99, min_proto: 99, session: 1, cursor: None, policy: ReplicaPolicy::default() };
    let frame = seal_with(&mut phone.client, &hello);
    phone.t.send(w.hub.device_id(), frame).await.unwrap();
    let events = w.settle(&mut [&mut phone]).await;
    assert!(events.iter().any(|e| matches!(e,
        PhoneEvent::HubError { code: birdsong_sync::protocol::ErrorCode::UnsupportedVersion, .. })));
    assert!(phone.client.replica().is_empty());
}

#[tokio::test]
async fn frames_wait_for_offline_phone() {
    let mut w = world();
    let mut phone = w.pair("p").await;
    phone.client.hello().await.unwrap();
    w.net.set_online(phone.identity.device_id(), false);
    // The hello reached the hub; its snapshot goes to the mailbox.
    let i = w.hub_t.try_recv().unwrap();
    w.hub.handle_frame(i.from, &i.frame).await.unwrap();
    assert!(w.net.mailbox_len(phone.identity.device_id()) > 0);
    w.net.set_online(phone.identity.device_id(), true);
    let events = w.settle(&mut [&mut phone]).await;
    assert!(synced_snapshot(&events));
    assert!(FrameHeader::parse(&[0u8; 10]).is_err());
}

#[tokio::test]
async fn running_tasks_sync_end_to_end() {
    // Hub and phone in their own tasks, as the apps run them.
    let store = store();
    let net = MemoryNetwork::new();
    let state = HubState::new().unwrap();
    let hub_t = Arc::new(net.connect(state.identity.device_id()));
    let mut hub = Hub::new(
        store.clone(),
        hub_t.clone(),
        Arc::new(StoreCommandHandler::new(store.clone(), None)),
        state,
        None,
        HubConfig::default(),
    )
    .unwrap();
    let offer = hub.start_pairing(None, None, Duration::from_secs(60)).await.unwrap();
    let (ctl_tx, ctl_rx) = tokio::sync::mpsc::channel(8);
    let hub_task = tokio::spawn(hub.run(ctl_rx, Duration::from_millis(20)));

    let identity = Identity::generate().unwrap();
    let phone_t = Arc::new(net.connect(identity.device_id()));
    let (link, sas) =
        birdsong_sync::replica::pair(&*phone_t, &identity, offer, "runner", "ios", Duration::from_secs(5)).await.unwrap();
    assert_eq!(sas.len(), 6);
    let client = PhoneClient::new(link, MemoryReplica::new(), phone_t.clone(), ReplicaPolicy::default());
    let mut events = client.subscribe();
    let phone_task = tokio::spawn(client.run());
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
    assert!(matches!(first, PhoneEvent::Synced { snapshot: true, .. }));
    store.ingest("mx", AccountKind::Matrix, &incoming("live", "room", now(), "live update")).unwrap();
    loop {
        let e = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
        if matches!(e, PhoneEvent::Synced { snapshot: false, records, .. } if records > 0) {
            break;
        }
    }
    let (reply, rx) = tokio::sync::oneshot::channel();
    ctl_tx.send(birdsong_sync::hub::HubControl::Devices { reply }).await.unwrap();
    assert_eq!(rx.await.unwrap().len(), 1);
    let (reply, rx) = tokio::sync::oneshot::channel();
    ctl_tx.send(birdsong_sync::hub::HubControl::Revoke { device: identity.device_id(), reply }).await.unwrap();
    assert!(rx.await.unwrap().unwrap());
    let client = tokio::time::timeout(Duration::from_secs(5), phone_task).await.unwrap().unwrap();
    assert!(client.is_revoked());
    drop(ctl_tx);
    tokio::time::timeout(Duration::from_secs(5), hub_task).await.unwrap().unwrap();
}
