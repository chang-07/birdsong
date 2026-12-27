//! Live sync with the Mac hub, exported to Swift as `BirdsongSync`.
//!
//! The engine owns a small Tokio runtime. `pair` runs the pairing exchange of
//! `birdsong-sync` and keeps the new link in memory until the person confirms
//! that the 6-digit code matches the Mac's. `start` runs a `PhoneClient` over
//! the chosen transport: it fills the replica (through [`SqlReplica`]) and
//! delivers the command queue, one stable id per command.
//!
//! Secrets (the device identity and the link keys) never touch a file: they go
//! through [`KeyStore`], which Swift implements with the Keychain. Settings that
//! are not secret (mode, relay URL, push token, last sync time) live in the
//! replica's `mobile_sync_meta` table.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::now_millis;
use birdsong_sync::protocol::{Command, CommandOutcome};
use birdsong_sync::replica::{HubLink, PhoneClient, PhoneEvent};
use birdsong_sync::transport::relay::{DEFAULT_RELAY_URL, RelayConfig, RelayTransport};
use birdsong_sync::{ConnectionState, Identity, PairingOffer, ReplicaPolicy, Transport, TransportEvent};
use parking_lot::Mutex;
use tokio::runtime::Runtime;
use tokio::sync::{Notify, broadcast, oneshot, watch};
use tokio::task::JoinHandle;

use crate::replica_store::{self, SqlReplica};
use crate::types::{MobileError, MobileResult, OutboxCommand};
use crate::{BirdsongReplica, SyncEngine, commands};

const IDENTITY_KEY: &str = "sync.identity";
const LINK_KEY: &str = "sync.hub-link";
const MODE_KEY: &str = "mode";
const RELAY_URL_KEY: &str = "relay_url";
const PUSH_TOKEN_KEY: &str = "push_token";
const LAST_SYNC_KEY: &str = "last_sync";
const PAIR_TIMEOUT: Duration = Duration::from_secs(60);
const PLATFORM: &str = "ios";

/// Implemented in Swift with the Keychain. Holds the device identity and the
/// link keys. Values are opaque bytes. Calls come from a background thread.
#[uniffi::export(with_foreign)]
pub trait KeyStore: Send + Sync {
    /// The value for `key`, or `None` when there is none.
    fn load(&self, key: String) -> Result<Option<Vec<u8>>, MobileError>;
    /// Saves `value` for `key`, replacing an old value.
    fn store(&self, key: String, value: Vec<u8>) -> Result<(), MobileError>;
    /// Deletes `key`. Deleting a missing key is not an error.
    fn remove(&self, key: String) -> Result<(), MobileError>;
}

/// Implemented in Swift. Called on a background thread after every status change.
#[uniffi::export(with_foreign)]
pub trait SyncStatusListener: Send + Sync {
    fn on_status(&self, status: SyncStatus);
}

/// How the phone reaches the Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SyncMode {
    /// Through the Birdsong relay (end-to-end encrypted). The default.
    Relay,
    /// Straight to the Mac with iroh. Not in this build yet.
    PeerToPeer,
}

impl SyncMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Relay => "relay",
            Self::PeerToPeer => "p2p",
        }
    }

    fn parse(s: &str) -> Self {
        if s == "p2p" { Self::PeerToPeer } else { Self::Relay }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SyncState {
    /// No Mac is paired.
    NotPaired,
    /// `pair` succeeded; the person must compare the codes and call `confirm_pairing`.
    AwaitingConfirmation,
    /// Paired, and sync is not running.
    Stopped,
    /// Sync runs and is trying to reach the relay or the Mac.
    Connecting,
    /// Connected; frames flow.
    Online,
    /// Sync runs, but the network is down. It retries on its own.
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SyncStatus {
    pub state: SyncState,
    pub mode: SyncMode,
    /// The relay in use (or used when sync starts).
    pub relay_url: String,
    /// The paired Mac's name and id (hex), when paired.
    pub mac_name: Option<String>,
    pub mac_id: Option<String>,
    /// Milliseconds since 1970.
    pub paired_at: Option<i64>,
    /// When the replica last reached the Mac's state. Milliseconds since 1970.
    pub last_sync: Option<i64>,
    /// Commands queued on the phone that the Mac has not answered yet.
    pub pending_commands: u32,
    /// The last problem, for the Settings screen. Cleared on the next success.
    pub last_error: Option<String>,
}

/// What `pair` returns: show the code next to the Mac's and ask if they match.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairingCheck {
    pub mac_name: String,
    /// Six digits, for example "042917". Show it as "042 917".
    pub confirmation_code: String,
}

/// Builds a transport for a device identity and relay URL. Tests swap in the
/// in-memory transport here.
pub(crate) type TransportFactory = Arc<dyn Fn(&Identity, &str) -> MobileResult<Arc<dyn Transport>> + Send + Sync>;

struct Running {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
    transport: Arc<dyn Transport>,
}

#[derive(Default)]
struct State {
    pending_pair: Option<HubLink>,
    /// The confirmed link, as last loaded or saved.
    link: Option<HubLink>,
    running: Option<Running>,
    /// A stopped task that may still be closing its transport. The next `start`
    /// waits for it, so two tasks never sync at once.
    parked: Option<JoinHandle<()>>,
    /// Counts `start` calls, so a task that ends on its own clears only its own run.
    generation: u64,
    connection: Option<ConnectionState>,
    last_error: Option<String>,
}

struct Shared {
    replica: Arc<BirdsongReplica>,
    keystore: Arc<dyn KeyStore>,
    factory: Option<TransportFactory>,
    state: Mutex<State>,
    commands: Arc<Notify>,
    listener: Mutex<Option<Arc<dyn SyncStatusListener>>>,
    /// Counts completed syncs, so `sync_now` can wait for the next one.
    synced: watch::Sender<u64>,
}

/// Wakes the engine when the UI queues a command. Holds no reference to the replica.
struct CommandPoke(Arc<Notify>);

impl SyncEngine for CommandPoke {
    fn attached(&self, _replica: std::sync::Weak<BirdsongReplica>) {}

    fn commands_queued(&self) {
        self.0.notify_one();
    }
}

/// Pairs this iPhone with a Mac and keeps the replica in sync with it.
#[derive(uniffi::Object)]
pub struct BirdsongSync {
    shared: Arc<Shared>,
    runtime: Mutex<Option<Runtime>>,
    handle: tokio::runtime::Handle,
}

impl std::fmt::Debug for BirdsongSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BirdsongSync").finish_non_exhaustive()
    }
}

fn keychain_json<T: serde::de::DeserializeOwned>(keystore: &dyn KeyStore, key: &str) -> MobileResult<Option<T>> {
    match keystore.load(key.into())? {
        Some(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).map_err(|e| MobileError::Keychain { message: format!("{key}: {e}") })?,
        )),
        None => Ok(None),
    }
}

fn save_json<T: serde::Serialize>(keystore: &dyn KeyStore, key: &str, value: &T) -> MobileResult<()> {
    keystore.store(key.into(), serde_json::to_vec(value)?)
}

fn p2p_unavailable() -> MobileError {
    MobileError::Unavailable {
        message: "Peer-to-peer sync is not available yet. Use on-server sync for now.".into(),
    }
}

impl Shared {
    fn mode(&self) -> SyncMode {
        replica_store::meta(self.replica.store(), MODE_KEY).ok().flatten().map(|m| SyncMode::parse(&m)).unwrap_or(SyncMode::Relay)
    }

    /// The relay to use: the person's setting, else the one in the pairing offer,
    /// else Birdsong's own.
    fn relay_url(&self, link: Option<&HubLink>) -> String {
        replica_store::meta(self.replica.store(), RELAY_URL_KEY)
            .ok()
            .flatten()
            .or_else(|| link.and_then(|l| l.relay_url.clone()))
            .unwrap_or_else(|| DEFAULT_RELAY_URL.to_string())
    }

    fn identity(&self) -> MobileResult<Identity> {
        if let Some(id) = keychain_json::<Identity>(&*self.keystore, IDENTITY_KEY)? {
            return Ok(id);
        }
        let id = Identity::generate()?;
        save_json(&*self.keystore, IDENTITY_KEY, &id)?;
        Ok(id)
    }

    fn link(&self) -> MobileResult<Option<HubLink>> {
        if let Some(link) = self.state.lock().link.clone() {
            return Ok(Some(link));
        }
        let link = keychain_json::<HubLink>(&*self.keystore, LINK_KEY)?;
        self.state.lock().link = link.clone();
        Ok(link)
    }

    fn transport(&self, identity: &Identity, mode: SyncMode, relay_url: &str) -> MobileResult<Arc<dyn Transport>> {
        match mode {
            // The `p2p` transport of birdsong-sync plugs in here when it lands.
            SyncMode::PeerToPeer => Err(p2p_unavailable()),
            SyncMode::Relay => match &self.factory {
                Some(f) => f(identity, relay_url),
                None => Ok(Arc::new(RelayTransport::start(identity, RelayConfig::new(relay_url)))),
            },
        }
    }

    fn status(&self) -> SyncStatus {
        let link = self.link().ok().flatten();
        let store = self.replica.store();
        let pending = commands::queued(store, u32::MAX).map(|q| u32::try_from(q.len()).unwrap_or(u32::MAX)).unwrap_or(0);
        let last_sync = replica_store::meta(store, LAST_SYNC_KEY).ok().flatten().and_then(|s| s.parse().ok());
        let st = self.state.lock();
        let state = if st.pending_pair.is_some() {
            SyncState::AwaitingConfirmation
        } else if link.is_none() {
            SyncState::NotPaired
        } else if st.running.is_none() {
            SyncState::Stopped
        } else {
            match st.connection {
                Some(ConnectionState::Connected) => SyncState::Online,
                Some(ConnectionState::Disconnected) => SyncState::Offline,
                _ => SyncState::Connecting,
            }
        };
        let shown = st.pending_pair.as_ref().or(link.as_ref());
        SyncStatus {
            state,
            mode: self.mode(),
            relay_url: self.relay_url(shown),
            mac_name: shown.map(|l| l.name.clone()),
            mac_id: shown.map(|l| l.id.to_hex()),
            paired_at: shown.map(|l| l.paired_at),
            last_sync,
            pending_commands: pending,
            last_error: st.last_error.clone(),
        }
    }

    fn notify_status(&self) {
        let listener = self.listener.lock().clone();
        if let Some(l) = listener {
            l.on_status(self.status());
        }
    }

    fn set_connection(&self, c: ConnectionState) {
        {
            let mut st = self.state.lock();
            st.connection = Some(c);
            if c == ConnectionState::Connected {
                st.last_error = None;
            }
        }
        self.notify_status();
    }

    fn set_error(&self, message: impl Into<String>) {
        self.state.lock().last_error = Some(message.into());
        self.notify_status();
    }

    fn save_link(&self, link: &HubLink) {
        if let Err(e) = save_json(&*self.keystore, LINK_KEY, link) {
            tracing::warn!("could not save the sync link: {e}");
        }
        self.state.lock().link = Some(link.clone());
    }

    /// Forgets the Mac: keys, link and all synced data.
    fn forget(&self) -> MobileResult<()> {
        {
            let mut st = self.state.lock();
            st.link = None;
            st.pending_pair = None;
            st.connection = None;
        }
        self.keystore.remove(LINK_KEY.into())?;
        // A new identity for the next pairing, so the old Mac cannot link the two.
        self.keystore.remove(IDENTITY_KEY.into())?;
        replica_store::wipe_replica(&self.replica)?;
        Ok(())
    }
}

fn to_wire(command: &OutboxCommand) -> Command {
    match command.clone() {
        OutboxCommand::SendMessage { conversation_id, body } => Command::SendMessage { conversation_id, body },
        OutboxCommand::ApproveDraft { draft_id, body } => Command::ApproveDraft { draft_id, edited_body: body },
        OutboxCommand::DiscardDraft { draft_id } => Command::DiscardDraft { draft_id },
        OutboxCommand::MarkRead { conversation_id, read } => Command::MarkRead { conversation_id, read },
        OutboxCommand::Archive { conversation_id, archived } => Command::Archive { conversation_id, archived },
        OutboxCommand::Mute { conversation_id, muted } => Command::Mute { conversation_id, muted },
    }
}

type Client = PhoneClient<SqlReplica, Arc<dyn Transport>>;

/// Hands queued commands the client does not carry yet to it.
async fn deliver_queue(shared: &Shared, client: &mut Client, carried: &mut HashSet<String>) {
    let queued = match commands::queued_for_wire(shared.replica.store(), 200) {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!("could not read the command queue: {e}");
            return;
        }
    };
    for (q, attempt) in queued {
        let wire = commands::wire_id(&q.id, attempt);
        if carried.insert(wire.clone()) {
            client.send_command_with_id(wire, q.created_at, to_wire(&q.command)).await;
        }
    }
}

fn handle_events(shared: &Shared, events: Vec<PhoneEvent>, carried: &mut HashSet<String>) {
    for e in events {
        match e {
            PhoneEvent::Synced { .. } => {
                let now = now_millis().to_string();
                if let Err(e) = replica_store::set_meta(shared.replica.store(), LAST_SYNC_KEY, Some(&now)) {
                    tracing::warn!("could not save the sync time: {e}");
                }
                shared.synced.send_modify(|n| *n = n.wrapping_add(1));
                shared.notify_status();
            }
            PhoneEvent::CommandResult { id, outcome } => {
                carried.remove(&id);
                let queue_id = commands::queue_id(&id).to_string();
                let r = match outcome {
                    CommandOutcome::Done { .. } => shared.replica.mark_delivered(&[queue_id]),
                    CommandOutcome::Failed { message, .. } => shared.replica.mark_failed(&queue_id, &message),
                };
                if let Err(e) = r {
                    tracing::warn!("could not record a command result: {e}");
                }
                shared.notify_status();
            }
            PhoneEvent::HubError { message, .. } => shared.set_error(format!("The Mac refused to sync: {message}")),
            // Handled after the frame: the client is revoked then.
            PhoneEvent::Revoked => {}
        }
    }
}

async fn drive(
    shared: Arc<Shared>,
    link: HubLink,
    transport: Arc<dyn Transport>,
    mut stop: oneshot::Receiver<()>,
    previous: Option<JoinHandle<()>>,
    generation: u64,
) {
    if let Some(p) = previous {
        let _ = p.await;
    }
    let mut client: Client =
        PhoneClient::new(link, SqlReplica::new(shared.replica.clone()), Arc::new(transport.clone()), ReplicaPolicy::default());
    let mut events = transport.subscribe();
    let push_token = replica_store::meta(shared.replica.store(), PUSH_TOKEN_KEY).ok().flatten();
    let mut carried = HashSet::new();
    let state = transport.state();
    shared.set_connection(state);
    if state == ConnectionState::Connected {
        let _ = client.hello().await;
        if let Some(t) = &push_token {
            let _ = transport.register_push_token(t).await;
        }
    }
    deliver_queue(&shared, &mut client, &mut carried).await;
    let mut stopped = false;
    let mut retry = tokio::time::interval(Duration::from_secs(30));
    retry.tick().await;
    let mut trim = tokio::time::interval(Duration::from_secs(3600));
    trim.tick().await;
    loop {
        tokio::select! {
            _ = &mut stop => {
                stopped = true;
                break;
            }
            inbound = transport.recv() => {
                let Some(inbound) = inbound else { break };
                match client.handle_frame(inbound.from, &inbound.frame).await {
                    Ok(evs) => handle_events(&shared, evs, &mut carried),
                    Err(e) => tracing::debug!("dropped a sync frame: {e}"),
                }
                if client.is_revoked() {
                    break;
                }
                // The link holds the replay counters; keep them across restarts.
                shared.save_link(client.link());
            }
            ev = events.recv() => match ev {
                Ok(TransportEvent::State(ConnectionState::Connected)) => {
                    shared.set_connection(ConnectionState::Connected);
                    let _ = client.hello().await;
                    if let Some(t) = &push_token {
                        let _ = transport.register_push_token(t).await;
                    }
                    deliver_queue(&shared, &mut client, &mut carried).await;
                }
                Ok(TransportEvent::State(ConnectionState::Closed)) | Err(broadcast::error::RecvError::Closed) => break,
                Ok(TransportEvent::State(s)) => shared.set_connection(s),
                Ok(TransportEvent::Rejected { reason, .. }) => shared.set_error(format!("The relay refused a message: {reason}")),
                _ => {}
            },
            _ = shared.commands.notified() => {
                deliver_queue(&shared, &mut client, &mut carried).await;
                shared.notify_status();
            }
            _ = retry.tick() => client.retry_commands().await,
            _ = trim.tick() => {
                use birdsong_sync::replica::ReplicaStore as _;
                let mut store = SqlReplica::new(shared.replica.clone());
                if let Err(e) = store.compact(&ReplicaPolicy::default(), now_millis()) {
                    tracing::warn!("replica compaction failed: {e}");
                }
            }
        }
    }
    transport.close().await;
    if client.is_revoked() {
        // The replica was wiped by the client; forget the keys too.
        if let Err(e) = shared.forget() {
            tracing::warn!("could not forget the Mac after it unpaired this iPhone: {e}");
        }
        shared.state.lock().running = None;
        shared.set_error("Your Mac removed this iPhone. Pair again to keep using Birdsong here.");
    } else if !stopped {
        // The transport closed on its own. Show sync as stopped; the next `start`
        // (the app does one when it comes to the foreground) tries again.
        let ours = {
            let mut st = shared.state.lock();
            let ours = st.generation == generation && st.running.is_some();
            if ours {
                st.running = None;
                st.connection = None;
            }
            ours
        };
        if ours {
            shared.set_error("Sync stopped because the connection closed.");
        }
    }
}

impl BirdsongSync {
    /// An engine whose transports come from `factory` (tests use the in-memory network).
    pub(crate) fn with_factory(
        replica: Arc<BirdsongReplica>,
        keystore: Arc<dyn KeyStore>,
        factory: Option<TransportFactory>,
    ) -> MobileResult<Arc<Self>> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("birdsong-sync")
            .enable_all()
            .build()?;
        let handle = runtime.handle().clone();
        let commands = Arc::new(Notify::new());
        replica.attach_sync(Arc::new(CommandPoke(commands.clone())));
        let shared = Arc::new(Shared {
            replica,
            keystore,
            factory,
            state: Mutex::new(State::default()),
            commands,
            listener: Mutex::new(None),
            synced: watch::channel(0).0,
        });
        Ok(Arc::new(Self { shared, runtime: Mutex::new(Some(runtime)), handle }))
    }

    async fn on_runtime<T: Send + 'static>(
        &self,
        f: impl std::future::Future<Output = MobileResult<T>> + Send + 'static,
    ) -> MobileResult<T> {
        self.handle.spawn(f).await.map_err(|e| MobileError::Sync { message: format!("sync task failed: {e}") })?
    }
}

#[uniffi::export]
impl BirdsongSync {
    /// Opens the engine on `replica`. Keys go through `keystore`.
    #[uniffi::constructor]
    pub fn new(replica: Arc<BirdsongReplica>, keystore: Arc<dyn KeyStore>) -> MobileResult<Arc<Self>> {
        Self::with_factory(replica, keystore, None)
    }

    /// Pairs with the Mac whose code is `payload` (the `BIRDSONG1:` text from the
    /// QR code, or typed). Returns the confirmation code; show it and ask the
    /// person whether it matches the Mac's, then call `confirm_pairing`.
    pub async fn pair(&self, payload: String, device_name: String, mode: SyncMode) -> MobileResult<PairingCheck> {
        let offer = PairingOffer::decode(&payload).map_err(|e| MobileError::Invalid { message: e.to_string() })?;
        if offer.expired() {
            return Err(MobileError::Invalid { message: "This code has expired. Show a new code on your Mac.".into() });
        }
        if mode == SyncMode::PeerToPeer {
            return Err(p2p_unavailable());
        }
        if self.shared.link()?.is_some() {
            return Err(MobileError::Invalid { message: "This iPhone is already paired. Unpair it first.".into() });
        }
        let shared = self.shared.clone();
        let name: String = device_name.trim().chars().take(64).collect();
        let name = if name.is_empty() { "iPhone".to_string() } else { name };
        let check = self
            .on_runtime(async move {
                let identity = shared.identity()?;
                // Pairing goes through the relay the Mac opened the slot on.
                let url = offer.relay_url.clone().unwrap_or_else(|| shared.relay_url(None));
                let transport = shared.transport(&identity, mode, &url)?;
                let result =
                    birdsong_sync::replica::pair(&*transport, &identity, offer, &name, PLATFORM, PAIR_TIMEOUT).await;
                transport.close().await;
                let (link, sas) = result?;
                replica_store::set_meta(shared.replica.store(), MODE_KEY, Some(mode.as_str()))?;
                let check = PairingCheck { mac_name: link.name.clone(), confirmation_code: sas };
                shared.state.lock().pending_pair = Some(link);
                Ok(check)
            })
            .await;
        if let Err(e) = &check {
            self.shared.set_error(e.to_string());
        } else {
            self.shared.state.lock().last_error = None;
            self.shared.notify_status();
        }
        check
    }

    /// `matches = true` keeps the pairing from `pair` and saves its keys. `false`
    /// drops it; the person should then remove this iPhone on the Mac.
    pub fn confirm_pairing(&self, matches: bool) -> MobileResult<()> {
        let pending = self.shared.state.lock().pending_pair.take();
        let Some(link) = pending else { return Err(MobileError::Invalid { message: "No pairing waits for confirmation.".into() }) };
        if matches {
            save_json(&*self.shared.keystore, LINK_KEY, &link)?;
            self.shared.state.lock().link = Some(link);
        } else {
            // Someone else may hold this pairing. The next try uses a new identity.
            self.shared.keystore.remove(IDENTITY_KEY.into())?;
        }
        self.shared.notify_status();
        Ok(())
    }

    /// Starts syncing with the paired Mac. Does nothing when sync already runs.
    pub fn start(&self) -> MobileResult<()> {
        let link = self.shared.link()?.ok_or(MobileError::NotPaired)?;
        if self.shared.state.lock().running.is_some() {
            return Ok(());
        }
        let mode = self.shared.mode();
        let identity = self.shared.identity()?;
        let url = self.shared.relay_url(Some(&link));
        let transport = {
            let _guard = self.handle.enter();
            self.shared.transport(&identity, mode, &url)
        };
        let transport = match transport {
            Ok(t) => t,
            Err(e) => {
                self.shared.set_error(e.to_string());
                return Err(e);
            }
        };
        let (stop, stop_rx) = oneshot::channel();
        let mut st = self.shared.state.lock();
        let previous = st.parked.take();
        st.generation = st.generation.wrapping_add(1);
        let task = self.handle.spawn(drive(self.shared.clone(), link, transport.clone(), stop_rx, previous, st.generation));
        st.running = Some(Running { stop, task, transport });
        st.connection = Some(ConnectionState::Connecting);
        drop(st);
        self.shared.notify_status();
        Ok(())
    }

    /// Stops syncing. Queued commands stay queued.
    pub fn stop(&self) {
        {
            let mut st = self.shared.state.lock();
            if let Some(r) = st.running.take() {
                let _ = r.stop.send(());
                // The next `start` waits for this task to finish.
                st.parked = Some(r.task);
            }
            st.connection = None;
        }
        self.shared.notify_status();
    }

    /// Changes how the phone reaches the Mac. The pairing stays. Sync restarts
    /// when it was running. Peer-to-peer fails with `Unavailable` until it lands.
    pub fn set_mode(&self, mode: SyncMode) -> MobileResult<()> {
        if mode == SyncMode::PeerToPeer {
            return Err(p2p_unavailable());
        }
        replica_store::set_meta(self.shared.replica.store(), MODE_KEY, Some(mode.as_str()))?;
        self.restart_if_running()
    }

    /// Sets the relay for on-server sync; `None` goes back to the Mac's relay
    /// (from the pairing code) or Birdsong's own.
    pub fn set_relay_url(&self, url: Option<String>) -> MobileResult<()> {
        let url = url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
        if let Some(u) = &url
            && !(u.starts_with("wss://") || u.starts_with("ws://"))
        {
            return Err(MobileError::Invalid { message: "The relay address must start with wss://".into() });
        }
        replica_store::set_meta(self.shared.replica.store(), RELAY_URL_KEY, url.as_deref())?;
        self.restart_if_running()
    }

    pub fn sync_status(&self) -> SyncStatus {
        self.shared.status()
    }

    /// Calls `listener` after every status change; `None` stops the calls.
    pub fn set_status_listener(&self, listener: Option<Arc<dyn SyncStatusListener>>) {
        *self.shared.listener.lock() = listener;
    }

    /// Forgets the Mac: stops sync, deletes the keys and the link from the
    /// Keychain, and deletes every synced message and queued command. The Mac
    /// still lists this iPhone until someone removes it there.
    pub fn unpair(&self) -> MobileResult<()> {
        self.stop();
        self.shared.forget()?;
        self.shared.state.lock().last_error = None;
        self.shared.notify_status();
        Ok(())
    }

    /// Saves the APNs device token (hex) and gives it to the relay, so the relay
    /// can wake the app when a frame waits.
    pub fn register_push_token(&self, token: String) -> MobileResult<()> {
        let token = token.trim().to_string();
        if token.is_empty() {
            return Err(MobileError::Invalid { message: "push token is empty".into() });
        }
        replica_store::set_meta(self.shared.replica.store(), PUSH_TOKEN_KEY, Some(&token))?;
        let transport = self.shared.state.lock().running.as_ref().map(|r| r.transport.clone());
        if let Some(t) = transport {
            self.handle.spawn(async move {
                if let Err(e) = t.register_push_token(&token).await {
                    tracing::debug!("push token not registered yet: {e}");
                }
            });
        }
        Ok(())
    }

    /// For a background refresh: starts sync if needed and waits up to
    /// `timeout_ms` for the replica to catch up. Returns whether it did.
    pub async fn sync_now(&self, timeout_ms: u64) -> MobileResult<bool> {
        let mut synced = self.shared.synced.subscribe();
        synced.borrow_and_update();
        self.start()?;
        let wait = async move { synced.changed().await.is_ok() };
        self.on_runtime(async move { Ok(tokio::time::timeout(Duration::from_millis(timeout_ms), wait).await.unwrap_or(false)) })
            .await
    }
}

impl BirdsongSync {
    fn restart_if_running(&self) -> MobileResult<()> {
        let running = self.shared.state.lock().running.is_some();
        if running {
            self.stop();
            self.start()?;
        } else {
            self.shared.notify_status();
        }
        Ok(())
    }
}

impl Drop for BirdsongSync {
    fn drop(&mut self) {
        if let Some(r) = self.shared.state.lock().running.take() {
            let _ = r.stop.send(());
        }
        if let Some(rt) = self.runtime.lock().take() {
            rt.shutdown_background();
        }
    }
}
