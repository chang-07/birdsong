//! The mobile sync API end to end: a real hub (`birdsong-sync`'s `Hub` on a
//! `birdsong-core` store) and the phone's `BirdsongSync` on the in-memory
//! transport. Pairing, confirmation, snapshot, changes, commands, restart,
//! revocation and unpairing all go through the exported API.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use ::core::prelude::v1::test;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use birdsong_core::{Account as CoreAccount, AccountKind, IncomingMessage, Store, now_millis};
use async_trait::async_trait;
use birdsong_sync::hub::{CommandHandler, DeviceInfo, Hub, HubConfig, HubControl, HubEvent, HubState, StoreCommandHandler};
use birdsong_sync::protocol::{Command, CommandError, CommandOutcome};
use birdsong_sync::transport::p2p::{IrohConfig, IrohTransport};
use birdsong_sync::protocol::{
    AccountRecord, ConversationRecord, Cursor, Entity, EntityKind, MessageRecord, ReceiptState, Record,
};
use birdsong_sync::replica::ReplicaStore;
use birdsong_sync::transport::memory::MemoryNetwork;
use birdsong_sync::{Identity, Transport};
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};

use crate::engine::TransportFactory;
use crate::replica_store::SqlReplica;
use crate::*;

#[derive(Default)]
struct MemoryKeyStore {
    items: Mutex<HashMap<String, Vec<u8>>>,
}

impl KeyStore for MemoryKeyStore {
    fn load(&self, key: String) -> Result<Option<Vec<u8>>, MobileError> {
        Ok(self.items.lock().get(&key).cloned())
    }
    fn store(&self, key: String, value: Vec<u8>) -> Result<(), MobileError> {
        self.items.lock().insert(key, value);
        Ok(())
    }
    fn remove(&self, key: String) -> Result<(), MobileError> {
        self.items.lock().remove(&key);
        Ok(())
    }
}

impl MemoryKeyStore {
    fn keys(&self) -> Vec<String> {
        let mut k: Vec<String> = self.items.lock().keys().cloned().collect();
        k.sort();
        k
    }
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn incoming(id: &str, thread: &str, title: &str, at: i64, body: &str) -> IncomingMessage {
    IncomingMessage {
        external_id: id.into(),
        thread_key: thread.into(),
        thread_title: title.into(),
        participants: vec!["sam@x.test".into()],
        sender_name: "Sam".into(),
        sender_handle: "sam@x.test".into(),
        sent_at: at,
        body: body.into(),
        read: false,
        ..Default::default()
    }
}

struct World {
    rt: tokio::runtime::Runtime,
    /// The hub listens peer-to-peer (iroh on loopback) instead of on the memory network.
    p2p: bool,
    net: MemoryNetwork,
    hub_store: Arc<Store>,
    control: mpsc::Sender<HubControl>,
    hub_events: tokio::sync::broadcast::Receiver<HubEvent>,
    _dir: tempfile::TempDir,
    replica: Arc<BirdsongReplica>,
    keys: Arc<MemoryKeyStore>,
    sync: Arc<BirdsongSync>,
}

const WORK: &str = "work";
const CHAT: &str = "chat";

fn world() -> World {
    world_with(None, false)
}

fn world_with(handler: Option<Arc<dyn CommandHandler>>, p2p: bool) -> World {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let net = MemoryNetwork::new();

    let hub_store = Arc::new(Store::in_memory().unwrap());
    for (id, kind, label) in [(WORK, AccountKind::Email, "Work"), (CHAT, AccountKind::Matrix, "Chat")] {
        hub_store
            .upsert_account(&CoreAccount {
                id: id.into(),
                kind,
                label: label.into(),
                self_handle: "me@x.test".into(),
                color_hex: "#2383E2".into(),
            })
            .unwrap();
    }
    let now = now_millis();
    let mut mail = incoming("m1", "t1", "Quarterly report", now - 60_000, "first part");
    mail.subject = Some("Quarterly report".into());
    mail.attachments =
        vec![birdsong_core::Attachment { filename: "q3.pdf".into(), mime_type: "application/pdf".into(), size: 1234, ..Default::default() }];
    let mail2 = incoming("m2", "t1", "Quarterly report", now - 30_000, "second part");
    hub_store.ingest_batch(WORK, AccountKind::Email, &[mail, mail2]).unwrap();
    hub_store.ingest_batch(CHAT, AccountKind::Matrix, &[incoming("c1", "r1", "Lunch", now - 10_000, "noon?")]).unwrap();

    let state = HubState::new().unwrap();
    let hub_transport: Arc<dyn Transport> = if p2p {
        Arc::new(rt.block_on(IrohTransport::start(&state.identity, IrohConfig::loopback())).unwrap())
    } else {
        Arc::new(net.connect(state.identity.device_id()))
    };
    let handler = handler.unwrap_or_else(|| Arc::new(StoreCommandHandler::new(hub_store.clone(), None)));
    let config = HubConfig { name: "Test Mac".into(), ..Default::default() };
    let hub = {
        let _guard = rt.enter();
        Hub::new(hub_store.clone(), Arc::new(hub_transport), handler, state, None, config).unwrap()
    };
    let hub_events = hub.subscribe();
    let (control, control_rx) = mpsc::channel(8);
    rt.spawn(hub.run(control_rx, Duration::from_millis(30)));

    let dir = tempfile::tempdir().unwrap();
    let replica = BirdsongReplica::open(dir.path().join("Birdsong").to_string_lossy().into_owned()).unwrap();
    let keys = Arc::new(MemoryKeyStore::default());
    let factory_net = net.clone();
    let factory: TransportFactory = Arc::new(move |identity: &Identity, _url: &str| {
        Ok(Arc::new(factory_net.connect(identity.device_id())) as Arc<dyn Transport>)
    });
    let sync = BirdsongSync::with_options(replica.clone(), keys.clone(), Some(factory), Some(IrohConfig::loopback())).unwrap();
    World { rt, p2p, net, hub_store, control, hub_events, _dir: dir, replica, keys, sync }
}

impl World {
    fn offer(&self) -> String {
        let (reply, rx) = oneshot::channel();
        let control = self.control.clone();
        // A P2P hub fills the hint from its transport.
        let relay_url = (!self.p2p).then(|| "wss://relay.example.test".to_string());
        self.rt.block_on(async move {
            control
                .send(HubControl::StartPairing {
                    relay_url,
                    p2p_hint: None,
                    ttl: Duration::from_secs(600),
                    reply,
                })
                .await
                .ok()
                .unwrap();
            rx.await.unwrap().unwrap().encode()
        })
    }

    fn pair(&mut self) -> PairingCheck {
        let payload = self.offer();
        let mode = if self.p2p { SyncMode::PeerToPeer } else { SyncMode::Relay };
        let check = self.rt.block_on(self.sync.pair(payload, "Test iPhone".into(), mode)).unwrap();
        // The Mac shows the same code.
        let deadline = Instant::now() + Duration::from_secs(15);
        let hub_sas = loop {
            match self.hub_events.try_recv() {
                Ok(HubEvent::DevicePaired { sas, .. }) => break sas,
                Ok(_) => {}
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Err(e) => panic!("the hub did not report the pairing: {e}"),
            }
        };
        assert_eq!(check.confirmation_code, hub_sas);
        check
    }

    fn pair_and_sync(&mut self) {
        self.pair();
        self.sync.confirm_pairing(true).unwrap();
        self.sync.start().unwrap();
        wait_until("the first snapshot", || {
            self.replica.conversations(ConversationFilter::Inbox, None, 50, None).unwrap().items.len() == 2
        });
    }

    fn devices(&self) -> Vec<birdsong_sync::hub::DeviceInfo> {
        let (reply, rx) = oneshot::channel();
        let control = self.control.clone();
        self.rt.block_on(async move {
            control.send(HubControl::Devices { reply }).await.ok().unwrap();
            rx.await.unwrap()
        })
    }

    fn nudge(&self) {
        let control = self.control.clone();
        self.rt.block_on(async move { control.send(HubControl::Nudge).await.ok().unwrap() });
    }
}

fn conv(account: &str, thread: &str) -> String {
    Store::identifier(&[account, thread])
}

#[test]
fn pair_confirm_snapshot_and_commands_round_trip() {
    let mut w = world();
    assert_eq!(w.sync.sync_status().state, SyncState::NotPaired);

    let check = w.pair();
    assert_eq!(check.mac_name, "Test Mac");
    assert_eq!(check.confirmation_code.len(), 6);
    assert!(check.confirmation_code.chars().all(|c| c.is_ascii_digit()));
    let status = w.sync.sync_status();
    assert_eq!(status.state, SyncState::AwaitingConfirmation);
    assert_eq!(status.mac_name.as_deref(), Some("Test Mac"));
    // Nothing is saved before the person confirms; only the identity exists.
    assert_eq!(w.keys.keys(), vec!["sync.identity".to_string()]);
    assert!(matches!(w.sync.start(), Err(MobileError::NotPaired)));

    w.sync.confirm_pairing(true).unwrap();
    assert_eq!(w.keys.keys(), vec!["sync.hub-link".to_string(), "sync.identity".to_string()]);
    let status = w.sync.sync_status();
    assert_eq!(status.state, SyncState::Stopped);
    assert_eq!(status.relay_url, "wss://relay.example.test");
    assert_eq!(status.mode, SyncMode::Relay);

    // Snapshot.
    w.sync.start().unwrap();
    wait_until("the first snapshot", || {
        w.replica.conversations(ConversationFilter::Inbox, None, 50, None).unwrap().items.len() == 2
    });
    wait_until("online status with a sync time", || {
        let s = w.sync.sync_status();
        s.state == SyncState::Online && s.last_sync.is_some()
    });
    let t1 = conv(WORK, "t1");
    let page = w.replica.messages(t1.clone(), None, 50).unwrap();
    assert_eq!(page.messages.len(), 2);
    assert_eq!(page.messages[0].body, "first part");
    assert_eq!(page.messages[0].subject.as_deref(), Some("Quarterly report"));
    assert_eq!(page.messages[0].attachments, vec![AttachmentInfo { filename: "q3.pdf".into(), mime_type: "application/pdf".into(), size: 1234 }]);
    assert_eq!(w.replica.counts().unwrap().unread, w.hub_store.counts().unwrap().unread);
    assert!(w.replica.counts().unwrap().unread > 0);
    assert_eq!(w.replica.accounts().unwrap().len(), 2);
    assert_eq!(w.replica.search("quarterly".into(), 10).unwrap().len(), 1);
    assert_eq!(w.replica.search("part".into(), 10).unwrap().len(), 2);

    // A command round trip: mark read on the phone → the Mac's store → result.
    w.replica.mark_read(t1.clone(), true).unwrap();
    wait_until("the Mac to mark the thread read", || {
        w.hub_store.conversation_meta(&t1).unwrap().unwrap().unread_count == 0
    });
    wait_until("the command to be delivered", || w.replica.queued_commands(None).unwrap().is_empty());
    assert_eq!(w.sync.sync_status().pending_commands, 0);

    // A command the Mac refuses (no dispatcher on this hub) comes back failed.
    let send = w.replica.send_message(t1.clone(), "on my way".into()).unwrap();
    wait_until("the refused send", || {
        w.replica.queued_commands(None).unwrap().iter().any(|q| q.id == send && q.status == CommandStatus::Failed)
    });
    // A retry goes out under a new wire id, so the Mac runs it again instead of
    // answering from its result cache; it fails again here.
    assert!(w.replica.retry_command(send.clone()).unwrap());
    wait_until("the retried send to fail again", || {
        w.replica.queued_commands(None).unwrap().iter().any(|q| q.id == send && q.status == CommandStatus::Failed)
    });

    // A change on the Mac reaches the phone as a changes batch.
    let now = now_millis();
    w.hub_store.ingest_batch(CHAT, AccountKind::Matrix, &[incoming("c2", "r1", "Lunch", now, "12:30 works")]).unwrap();
    w.nudge();
    let r1 = conv(CHAT, "r1");
    wait_until("the new chat message", || w.replica.messages(r1.clone(), None, 50).unwrap().messages.len() == 2);

    // Stop and start again: it resumes from the cursor.
    w.sync.stop();
    assert_eq!(w.sync.sync_status().state, SyncState::Stopped);
    w.sync.start().unwrap();
    w.hub_store.ingest_batch(CHAT, AccountKind::Matrix, &[incoming("c3", "r1", "Lunch", now + 1, "see you")]).unwrap();
    w.nudge();
    wait_until("the message after restart", || w.replica.messages(r1.clone(), None, 50).unwrap().messages.len() == 3);

    // The Mac removes the phone: the phone wipes its data and its keys.
    let device = w.devices()[0].id;
    let (reply, rx) = oneshot::channel();
    let control = w.control.clone();
    assert!(w.rt.block_on(async move {
        control.send(HubControl::Revoke { device, reply }).await.ok().unwrap();
        rx.await.unwrap().unwrap()
    }));
    wait_until("the phone to forget the Mac", || w.sync.sync_status().state == SyncState::NotPaired);
    assert!(w.replica.conversations(ConversationFilter::Inbox, None, 50, None).unwrap().items.is_empty());
    assert!(w.replica.queued_commands(None).unwrap().is_empty());
    assert!(w.keys.keys().is_empty());
    assert!(w.sync.sync_status().last_error.is_some());
    let _ = w.net.delivered();
}

#[test]
fn rejected_code_and_unpair_wipe_everything() {
    let mut w = world();
    // Saying the codes differ drops the pairing.
    w.pair();
    w.sync.confirm_pairing(false).unwrap();
    assert_eq!(w.sync.sync_status().state, SyncState::NotPaired);
    assert!(matches!(w.sync.confirm_pairing(true), Err(MobileError::Invalid { .. })));

    // Pair for real, sync, queue a command, then unpair.
    w.pair_and_sync();
    assert!(matches!(
        w.rt.block_on(w.sync.pair(w.offer(), "Again".into(), SyncMode::Relay)),
        Err(MobileError::Invalid { .. })
    ));
    w.sync.stop();
    w.replica.set_muted(conv(WORK, "t1"), true).unwrap();
    assert_eq!(w.sync.sync_status().pending_commands, 1);
    // Sync is stopped, so the Mac cannot be told.
    assert!(!w.rt.block_on(w.sync.unpair()).unwrap());
    assert_eq!(w.sync.sync_status().state, SyncState::NotPaired);
    assert!(w.keys.keys().is_empty());
    assert!(w.replica.conversations(ConversationFilter::Inbox, None, 50, None).unwrap().items.is_empty());
    assert!(w.replica.accounts().unwrap().is_empty());
    assert!(w.replica.queued_commands(None).unwrap().is_empty());
    assert_eq!(w.sync.sync_status().last_sync, None);
}

#[test]
fn bad_codes_and_peer_to_peer_give_clear_errors() {
    let w = world();
    let r = w.rt.block_on(w.sync.pair("BIRDSONG1:NOTACODE".into(), "x".into(), SyncMode::Relay));
    assert!(matches!(r, Err(MobileError::Invalid { .. })));
    let r = w.rt.block_on(w.sync.pair("hello".into(), "x".into(), SyncMode::Relay));
    assert!(matches!(r, Err(MobileError::Invalid { .. })));
    // A relay-only Mac cannot pair a peer-to-peer phone: it says so at once.
    let r = w.rt.block_on(w.sync.pair(w.offer(), "x".into(), SyncMode::PeerToPeer));
    match r {
        Err(MobileError::Unavailable { message }) => assert!(message.contains("does not use Peer-to-peer")),
        other => panic!("expected Unavailable, got {other:?}"),
    }
    w.sync.set_mode(SyncMode::PeerToPeer).unwrap();
    assert_eq!(w.sync.sync_status().mode, SyncMode::PeerToPeer);
    assert!(!w.sync.sync_status().direct_only);
    w.sync.set_direct_only(true).unwrap();
    assert!(w.sync.sync_status().direct_only);
    w.sync.set_direct_only(false).unwrap();
    assert!(!w.sync.sync_status().direct_only);
    w.sync.set_mode(SyncMode::Relay).unwrap();
    assert!(matches!(w.sync.start(), Err(MobileError::NotPaired)));
    assert!(matches!(w.sync.set_relay_url(Some("http://x".into())), Err(MobileError::Invalid { .. })));
    w.sync.set_relay_url(Some("wss://relay.example.org".into())).unwrap();
    assert_eq!(w.sync.sync_status().relay_url, "wss://relay.example.org");
    w.sync.set_relay_url(None).unwrap();
    assert_eq!(w.sync.sync_status().relay_url, "wss://relay.trybirdsong.org");
    w.sync.register_push_token("abcd".into()).unwrap();
    assert!(matches!(w.sync.register_push_token(" ".into()), Err(MobileError::Invalid { .. })));
}

#[test]
fn unpair_while_syncing_tells_the_mac() {
    let mut w = world();
    w.pair_and_sync();
    assert_eq!(w.devices().len(), 1);
    assert!(w.rt.block_on(w.sync.unpair()).unwrap(), "the Mac was told");
    wait_until("the Mac to forget the phone", || w.devices().is_empty());
    assert_eq!(w.sync.sync_status().state, SyncState::NotPaired);
    assert_eq!(w.sync.sync_status().last_error, None);
    assert!(w.keys.keys().is_empty());
    assert!(w.replica.accounts().unwrap().is_empty());
}

/// Answers every send as if the Mac had stopped in the middle of it.
struct StoppedMidSend;

#[async_trait]
impl CommandHandler for StoppedMidSend {
    async fn handle(&self, _device: &DeviceInfo, _command: &Command) -> CommandOutcome {
        CommandOutcome::Failed { code: CommandError::OutcomeUnknown, message: "unknown".into() }
    }
}

#[test]
fn a_send_with_an_unknown_outcome_says_check_the_chat_and_is_not_retried() {
    let mut w = world_with(Some(Arc::new(StoppedMidSend)), false);
    w.pair_and_sync();
    let send = w.replica.send_message(conv(WORK, "t1"), "on my way".into()).unwrap();
    let failed = || w.replica.queued_commands(None).unwrap().into_iter().find(|q| q.id == send && q.status == CommandStatus::Failed);
    wait_until("the unknown outcome", || failed().is_some());
    assert_eq!(failed().unwrap().error.as_deref(), Some(crate::engine::OUTCOME_UNKNOWN_TEXT));
    // Restarting sync (a Hello resends unanswered commands) does not send it again.
    w.sync.stop();
    w.sync.start().unwrap();
    wait_until("online again", || w.sync.sync_status().state == SyncState::Online);
    std::thread::sleep(Duration::from_millis(300));
    assert!(failed().is_some());
    assert_eq!(w.sync.sync_status().pending_commands, 0);
}

#[test]
fn peer_to_peer_pairs_syncs_commands_and_unpairs_over_loopback() {
    let mut w = world_with(None, true);
    w.pair_and_sync();
    let status = w.sync.sync_status();
    assert_eq!((status.mode, status.state), (SyncMode::PeerToPeer, SyncState::Online));
    let t1 = conv(WORK, "t1");
    w.replica.mark_read(t1.clone(), true).unwrap();
    wait_until("the Mac to mark the thread read", || w.hub_store.conversation_meta(&t1).unwrap().unwrap().unread_count == 0);
    // Restart: the phone dials the Mac again from the saved hint.
    w.sync.stop();
    w.sync.start().unwrap();
    let now = now_millis();
    w.hub_store.ingest_batch(CHAT, AccountKind::Matrix, &[incoming("c2", "r1", "Lunch", now, "12:30 works")]).unwrap();
    w.nudge();
    let r1 = conv(CHAT, "r1");
    wait_until("the new chat message", || w.replica.messages(r1.clone(), None, 50).unwrap().messages.len() == 2);
    assert!(w.rt.block_on(w.sync.unpair()).unwrap());
    wait_until("the Mac to forget the phone", || w.devices().is_empty());
}

fn cursor(seq: i64) -> Cursor {
    Cursor { epoch: "e".into(), seq }
}

fn message_record(id: &str, conversation: &str, body: &str) -> MessageRecord {
    MessageRecord {
        id: id.into(),
        conversation_id: conversation.into(),
        account_id: "a".into(),
        sender_name: "Sam".into(),
        sender_handle: "sam".into(),
        sent_at: now_millis(),
        subject: None,
        body: body.into(),
        truncated: false,
        outbound: false,
        read: false,
        attachments: Vec::new(),
        reactions: Vec::new(),
        receipt: ReceiptState::Read,
    }
}

#[test]
fn sql_replica_orders_records_and_skips_stale_ones() {
    let dir = tempfile::tempdir().unwrap();
    let replica = BirdsongReplica::open(dir.path().to_string_lossy().into_owned()).unwrap();
    let mut store = SqlReplica::new(replica.clone());
    assert_eq!(store.cursor(), None);
    let account = Entity::Account(AccountRecord { id: "a".into(), kind: "matrix".into(), label: "A".into(), color_hex: "#000".into() });
    let conversation = |title: &str| {
        Entity::Conversation(ConversationRecord {
            id: "c".into(),
            account_id: "a".into(),
            kind: "matrix".into(),
            title: title.into(),
            participants: vec!["sam".into()],
            last_activity: now_millis(),
            unread_count: 1,
            archived: false,
            muted: false,
        })
    };
    // The message comes before its conversation and account, as a change log may order them.
    let records = vec![
        Record::Upsert { seq: 3, entity: Entity::Message(message_record("m", "c", "hi")) },
        Record::Upsert { seq: 2, entity: conversation("Old title") },
        Record::Upsert { seq: 1, entity: account.clone() },
    ];
    store.apply_snapshot_part(7, true, true, &records, &cursor(3)).unwrap();
    assert_eq!(store.cursor(), Some(cursor(3)));
    let m = replica.messages("c".into(), None, 10).unwrap().messages;
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].delivery, DeliveryState::Read { at: m[0].sent_at });

    // An older change does not overwrite a newer one; a newer one does.
    store.apply_changes(&[Record::Upsert { seq: 1, entity: conversation("Stale") }], &cursor(4)).unwrap();
    assert_eq!(replica.conversation("c".into()).unwrap().unwrap().title, "Old title");
    store.apply_changes(&[Record::Upsert { seq: 5, entity: conversation("New title") }], &cursor(5)).unwrap();
    assert_eq!(replica.conversation("c".into()).unwrap().unwrap().title, "New title");

    // A message of a conversation the replica does not hold is skipped, not an error.
    store.apply_changes(&[Record::Upsert { seq: 6, entity: Entity::Message(message_record("x", "nope", "?")) }], &cursor(6)).unwrap();
    assert!(replica.store().message("x").unwrap().is_none());

    // Deletes.
    store.apply_changes(&[Record::Delete { seq: 7, kind: EntityKind::Message, id: "m".into() }], &cursor(7)).unwrap();
    assert!(replica.messages("c".into(), None, 10).unwrap().messages.is_empty());

    // A new snapshot drops what it does not name.
    store.apply_snapshot_part(8, true, true, &[Record::Upsert { seq: 9, entity: account }], &cursor(9)).unwrap();
    assert!(replica.conversation("c".into()).unwrap().is_none());
    assert_eq!(replica.accounts().unwrap().len(), 1);

    store.clear().unwrap();
    assert_eq!(store.cursor(), None);
    assert!(replica.accounts().unwrap().is_empty());
}

#[test]
fn swift_test_fixture_decodes_with_the_rust_decoder() {
    // The same text is `samplePairingPayload` in mobile/ios/BirdsongTests/TestSupport.swift.
    let text = "BIRDSONG1:AEAACAQDAQCQMBYIBEFAWDANBYHQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWAAAAAAPJBSXAAABW53TOM5C6L3SMVWGC6JOORZHSYTJOJSHG33OM4XG64THAAAAACSTOR2WI2LPEBGWCYY";
    let offer = birdsong_sync::PairingOffer::decode(text).unwrap();
    assert_eq!(offer.hub_name, "Studio Mac");
    assert_eq!(offer.relay_url.as_deref(), Some("wss://relay.trybirdsong.org"));
    assert_eq!(offer.p2p_hint, None);
    assert_eq!(offer.expires_at, 4_102_444_800);
    assert_eq!(offer.encode(), text);
}
