//! The Mac side: serves the store to paired devices and runs their commands.
//!
//! The hub reads the store's change log (`birdsong_core::changes`), turns changes
//! into [`Record`]s, and streams them to each phone in batches inside a small send
//! window. A phone that connects says where it stands (`Hello` with its cursor);
//! the hub resumes from there, or sends a full snapshot when the cursor is from
//! another epoch or older than the log's floor.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use birdsong_core::{Change, ChangeKind, Draft, OutboxError, OutboxStatus, Store};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::convert;
use crate::crypto::{DeviceId, Identity, PublicIdentity};
use crate::error::SyncError;
use crate::frame::{FrameHeader, FrameKind, SecureChannel};
use crate::pairing::{PairingOffer, PendingPairing};
use crate::protocol::*;
use crate::state_file;
use crate::transport::Transport;

#[derive(Debug, Clone)]
pub struct HubConfig {
    /// Shown on the phone when pairing.
    pub name: String,
    /// Batches a device may have unacknowledged.
    pub window: usize,
    /// Soft cap on the JSON size of one batch's records.
    pub batch_bytes: usize,
    /// Changes read from the log per batch.
    pub changes_per_batch: usize,
    /// Unacknowledged batches older than this are sent again.
    pub ack_timeout: Duration,
    /// Commands that send something are refused when older than this.
    pub send_command_max_age: Duration,
    /// Command results remembered for duplicate command ids.
    pub command_cache: usize,
    /// Devices not seen for this long no longer hold back log compaction.
    pub stale_device_after: Duration,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            name: "Mac".into(),
            window: 4,
            batch_bytes: 192 * 1024,
            changes_per_batch: 500,
            ack_timeout: Duration::from_secs(60),
            send_command_max_age: Duration::from_secs(24 * 3600),
            command_cache: 1024,
            stale_device_after: Duration::from_secs(30 * 86_400),
        }
    }
}

/// A paired device as the hub stores it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub id: DeviceId,
    pub public: PublicIdentity,
    pub name: String,
    pub platform: String,
    pub paired_at: Millis,
    pub last_seen: Option<Millis>,
    /// The last cursor this device confirmed it applied.
    pub acked: Option<Cursor>,
    channel: SecureChannel,
}

/// What a UI shows about a paired device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub platform: String,
    pub paired_at: Millis,
    pub last_seen: Option<Millis>,
}

impl DeviceRecord {
    pub fn info(&self) -> DeviceInfo {
        DeviceInfo {
            id: self.id,
            name: self.name.clone(),
            platform: self.platform.clone(),
            paired_at: self.paired_at,
            last_seen: self.last_seen,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedResult {
    device: DeviceId,
    id: String,
    outcome: CommandOutcome,
}

/// A command the hub started. It is saved before the command runs and removed when
/// its result is saved, so after a crash the hub knows which commands may have run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InProgress {
    device: DeviceId,
    id: String,
    /// The command sends something. Running it again could send it twice.
    sends: bool,
}

/// The result a phone gets for a send that was running when the Mac stopped.
pub fn interrupted_send_outcome() -> CommandOutcome {
    CommandOutcome::Failed {
        code: CommandError::OutcomeUnknown,
        message: "Unknown: the Mac stopped while sending this. Check the chat to see if it was sent.".into(),
    }
}

/// Everything the hub must keep across restarts. It holds secret keys: store it
/// with [`HubState::save`] (mode 0600) in the secrets folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubState {
    pub identity: Identity,
    pub devices: Vec<DeviceRecord>,
    #[serde(default)]
    results: VecDeque<CachedResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    in_progress: Vec<InProgress>,
    /// The UDP port the P2P transport listens on, kept so that the direct
    /// addresses in a phone's saved hint stay valid after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2p_port: Option<u16>,
}

impl HubState {
    pub fn new() -> Result<Self, SyncError> {
        Ok(Self {
            identity: Identity::generate()?,
            devices: Vec::new(),
            results: VecDeque::new(),
            in_progress: Vec::new(),
            p2p_port: None,
        })
    }

    /// Settles commands that were running when the hub last stopped. A send may have
    /// gone out, so it gets [`interrupted_send_outcome`] and never runs again. Other
    /// commands (mark read, archive, mute, discard) give the same end state when run
    /// twice, so they are forgotten and run again when the phone retries.
    /// Returns how many sends were settled this way.
    fn recover_interrupted(&mut self, cache: usize) -> usize {
        let mut settled = 0;
        for c in std::mem::take(&mut self.in_progress) {
            if !c.sends || self.results.iter().any(|r| r.device == c.device && r.id == c.id) {
                continue;
            }
            self.results.push_back(CachedResult { device: c.device, id: c.id, outcome: interrupted_send_outcome() });
            settled += 1;
        }
        while self.results.len() > cache.max(1) {
            self.results.pop_front();
        }
        settled
    }

    pub fn load_or_create(path: &Path) -> Result<Self, SyncError> {
        match state_file::load(path)? {
            Some(s) => Ok(s),
            None => {
                let s = Self::new()?;
                s.save(path)?;
                Ok(s)
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), SyncError> {
        state_file::save(path, self)
    }
}

/// Runs the commands phones send. The app implements this to reach connectors
/// (send, read receipts); [`StoreCommandHandler`] covers what the store alone can do.
#[async_trait]
pub trait CommandHandler: Send + Sync {
    async fn handle(&self, device: &DeviceInfo, command: &Command) -> CommandOutcome;
}

/// Sends an outbox item a person approved. The app's existing send path.
#[async_trait]
pub trait Dispatcher: Send + Sync {
    async fn send_approved(&self, outbox_id: &str, approver: &str) -> Result<(), String>;
}

/// Handles commands against the store. Mark read, archive, mute and discard change
/// only the store (the app should wrap this to also send read receipts). Sending
/// needs a [`Dispatcher`]; without one, send and approve answer `Unsupported`.
pub struct StoreCommandHandler {
    store: Arc<Store>,
    dispatcher: Option<Arc<dyn Dispatcher>>,
}

impl StoreCommandHandler {
    pub fn new(store: Arc<Store>, dispatcher: Option<Arc<dyn Dispatcher>>) -> Self {
        Self { store, dispatcher }
    }

    fn failed(code: CommandError, message: impl Into<String>) -> CommandOutcome {
        CommandOutcome::Failed { code, message: message.into() }
    }

    fn outbox_failure(e: OutboxError) -> CommandOutcome {
        match e {
            OutboxError::NotFound(_) => Self::failed(CommandError::NotFound, "no such draft"),
            OutboxError::NotPending(_, s) => Self::failed(CommandError::InvalidState, format!("draft is {s}")),
            other => Self::failed(CommandError::Internal, other.to_string()),
        }
    }

    fn conversation_exists(&self, id: &str) -> Result<bool, CommandOutcome> {
        self.store
            .conversation_meta(id)
            .map(|c| c.is_some())
            .map_err(|e| Self::failed(CommandError::Internal, e.to_string()))
    }

    async fn dispatch(&self, id: &str, approver: &str) -> CommandOutcome {
        let Some(d) = &self.dispatcher else {
            return Self::failed(CommandError::Unsupported, "this Mac cannot send from the phone yet");
        };
        match d.send_approved(id, approver).await {
            Ok(()) => CommandOutcome::Done { detail: Some(id.to_string()) },
            Err(e) => Self::failed(CommandError::SendFailed, e),
        }
    }
}

#[async_trait]
impl CommandHandler for StoreCommandHandler {
    async fn handle(&self, device: &DeviceInfo, command: &Command) -> CommandOutcome {
        let actor = format!("phone:{}", device.name);
        let done = CommandOutcome::Done { detail: None };
        let store_result = |r: Result<(), birdsong_core::StoreError>| match r {
            Ok(()) => CommandOutcome::Done { detail: None },
            Err(e) => Self::failed(CommandError::Internal, e.to_string()),
        };
        match command {
            Command::MarkRead { conversation_id, read }
            | Command::Archive { conversation_id, archived: read }
            | Command::Mute { conversation_id, muted: read } => {
                match self.conversation_exists(conversation_id) {
                    Ok(true) => {}
                    Ok(false) => return Self::failed(CommandError::NotFound, "no such conversation"),
                    Err(o) => return o,
                }
                store_result(match command {
                    Command::MarkRead { .. } => self.store.mark_read(conversation_id, *read),
                    Command::Archive { .. } => self.store.set_archived(conversation_id, *read),
                    _ => self.store.set_muted(conversation_id, *read),
                })
            }
            Command::DiscardDraft { draft_id } => match self.store.reject_draft(draft_id, &actor) {
                Ok(()) => done,
                Err(e) => Self::outbox_failure(e),
            },
            Command::ApproveDraft { draft_id, edited_body } => {
                if self.dispatcher.is_none() {
                    return self.dispatch(draft_id, &actor).await;
                }
                if let Err(e) = self.store.pending_item(draft_id) {
                    return Self::outbox_failure(e);
                }
                if let Some(body) = edited_body
                    && let Err(e) = self.store.edit_draft(draft_id, body, &actor)
                {
                    return Self::outbox_failure(e);
                }
                self.dispatch(draft_id, &actor).await
            }
            Command::SendMessage { conversation_id, body } => {
                if self.dispatcher.is_none() {
                    return self.dispatch("", &actor).await;
                }
                let conv = match self.store.conversation_meta(conversation_id) {
                    Ok(Some(c)) => c,
                    Ok(None) => return Self::failed(CommandError::NotFound, "no such conversation"),
                    Err(e) => return Self::failed(CommandError::Internal, e.to_string()),
                };
                let draft = Draft {
                    account_id: conv.account_id,
                    conversation_id: conv.id,
                    conversation_external_id: conv.external_id,
                    conversation_title: conv.title,
                    network: None,
                    body: body.clone(),
                    created_by: actor.clone(),
                    envelope: None,
                };
                match self.store.enqueue_draft(&draft) {
                    Ok(item) => self.dispatch(&item.id, &actor).await,
                    Err(e) => Self::failed(CommandError::Internal, e.to_string()),
                }
            }
            Command::Unknown => Self::failed(CommandError::Unsupported, "unknown command"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubEvent {
    DevicePaired { device: DeviceInfo, sas: String },
    DeviceRevoked(DeviceId),
    CommandHandled { device: DeviceId, id: String, outcome: CommandOutcome },
    /// A frame was dropped (unknown device, failed authentication, replay).
    FrameRejected { from: DeviceId, reason: String },
}

enum SnapItem {
    Accounts,
    Drafts,
    Conversation(String),
}

struct SnapshotRun {
    id: u64,
    cursor: Cursor,
    part: u32,
    items: VecDeque<SnapItem>,
}

enum Next {
    Snapshot(SnapshotRun),
    Changes { cursor: Cursor, announce: bool },
}

struct InFlight {
    batch: u64,
    commits: Option<Cursor>,
    sent: Instant,
}

struct Session {
    /// The phone's Hello session, echoed on every batch.
    id: u64,
    policy: ReplicaPolicy,
    next: Next,
    in_flight: VecDeque<InFlight>,
}

pub struct Hub<T: Transport> {
    store: Arc<Store>,
    transport: Arc<T>,
    handler: Arc<dyn CommandHandler>,
    state: HubState,
    state_path: Option<PathBuf>,
    config: HubConfig,
    pending: Vec<PendingPairing>,
    sessions: HashMap<DeviceId, Session>,
    events: broadcast::Sender<HubEvent>,
    next_batch: u64,
}

fn now_millis() -> Millis {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

impl<T: Transport> Hub<T> {
    /// Builds a hub and turns on the store's change log.
    pub fn new(
        store: Arc<Store>,
        transport: Arc<T>,
        handler: Arc<dyn CommandHandler>,
        state: HubState,
        state_path: Option<PathBuf>,
        config: HubConfig,
    ) -> Result<Self, SyncError> {
        store.enable_change_log()?;
        let mut state = state;
        let had_interrupted = !state.in_progress.is_empty();
        let settled = state.recover_interrupted(config.command_cache);
        if settled > 0 {
            tracing::warn!("{settled} phone send(s) were interrupted by the last stop; the phone will be told to check the chat");
        }
        if had_interrupted
            && let Some(p) = &state_path
            && let Err(e) = state.save(p)
        {
            tracing::warn!("could not save sync state: {e}");
        }
        let (events, _) = broadcast::channel(64);
        Ok(Self {
            store,
            transport,
            handler,
            state,
            state_path,
            config,
            pending: Vec::new(),
            sessions: HashMap::new(),
            events,
            // Batch ids grow across restarts too, so a phone can tell old batches from new.
            next_batch: u64::try_from(now_millis()).unwrap_or(1).saturating_mul(1000),
        })
    }

    pub fn device_id(&self) -> DeviceId {
        self.state.identity.device_id()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.events.subscribe()
    }

    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.state.devices.iter().map(DeviceRecord::info).collect()
    }

    pub fn state(&self) -> &HubState {
        &self.state
    }

    fn save(&self) {
        if let Some(p) = &self.state_path
            && let Err(e) = self.state.save(p)
        {
            tracing::warn!("could not save sync state: {e}");
        }
    }

    /// Makes a pairing offer for the QR code and opens its slot on the transport.
    /// Without a `p2p_hint`, the transport's own [`Transport::pairing_hint`] is used.
    pub async fn start_pairing(
        &mut self,
        relay_url: Option<String>,
        p2p_hint: Option<String>,
        ttl: Duration,
    ) -> Result<PairingOffer, SyncError> {
        self.pending.retain(|p| !p.offer.expired());
        // A P2P transport fills in how the phone can dial this Mac.
        let p2p_hint = p2p_hint.or_else(|| self.transport.pairing_hint());
        let offer = PairingOffer::new(&self.state.identity, &self.config.name, relay_url, p2p_hint, ttl.as_secs())?;
        self.transport.open_pairing(&offer.slot()?).await?;
        self.pending.push(PendingPairing::new(offer.clone()));
        Ok(offer)
    }

    /// Closes every open pairing offer at once (the person pressed Cancel). Pair
    /// requests that still arrive match no offer and are dropped.
    pub async fn cancel_pairing(&mut self) {
        self.pending.clear();
        if let Err(e) = self.transport.close_pairing().await {
            tracing::debug!("transport could not close pairing: {e}");
        }
    }

    /// Unpairs a device: tells it (best effort), cuts it off at the transport, and
    /// forgets its keys. Frames it sends afterwards are rejected.
    pub async fn revoke(&mut self, id: DeviceId) -> Result<bool, SyncError> {
        let Some(pos) = self.state.devices.iter().position(|d| d.id == id) else { return Ok(false) };
        let _ = self.send_to(id, &SyncMessage::Revoked).await;
        self.state.devices.remove(pos);
        self.sessions.remove(&id);
        self.state.results.retain(|r| r.device != id);
        self.state.in_progress.retain(|c| c.device != id);
        self.save();
        if let Err(e) = self.transport.revoke_peer(id).await {
            tracing::warn!("transport could not revoke {id:?}: {e}");
        }
        let _ = self.events.send(HubEvent::DeviceRevoked(id));
        Ok(true)
    }

    async fn send_to(&mut self, id: DeviceId, msg: &SyncMessage) -> Result<(), SyncError> {
        let bytes = msg.to_bytes()?;
        let dev = self.state.devices.iter_mut().find(|d| d.id == id).ok_or(SyncError::UnknownPeer(id))?;
        let frame = dev.channel.seal(&bytes)?;
        self.transport.send(id, frame).await?;
        Ok(())
    }

    fn reject(&self, from: DeviceId, reason: impl Into<String>) {
        let reason = reason.into();
        tracing::debug!("dropped frame from {from:?}: {reason}");
        let _ = self.events.send(HubEvent::FrameRejected { from, reason });
    }

    /// Handles one inbound frame. Bad frames are dropped and reported as
    /// [`HubEvent::FrameRejected`]; only store and transport failures are errors.
    pub async fn handle_frame(&mut self, from: DeviceId, frame: &[u8]) -> Result<(), SyncError> {
        let header = match FrameHeader::parse(frame) {
            Ok(h) => h,
            Err(e) => {
                self.reject(from, e.to_string());
                return Ok(());
            }
        };
        match header.kind {
            FrameKind::PairRequest => self.handle_pair_request(header.sender, frame).await,
            FrameKind::PairAccept => {
                self.reject(header.sender, "unexpected pair accept");
                Ok(())
            }
            FrameKind::Data => {
                let Some(dev) = self.state.devices.iter_mut().find(|d| d.id == header.sender) else {
                    self.reject(header.sender, SyncError::UnknownPeer(header.sender).to_string());
                    return Ok(());
                };
                let plain = match dev.channel.open(frame) {
                    Ok(p) => p,
                    Err(e) => {
                        self.reject(header.sender, e.to_string());
                        return Ok(());
                    }
                };
                dev.last_seen = Some(now_millis());
                match SyncMessage::from_bytes(&plain) {
                    Ok(msg) => self.handle_message(header.sender, msg).await,
                    Err(e) => {
                        self.reject(header.sender, format!("undecodable message: {e}"));
                        Ok(())
                    }
                }
            }
        }
    }

    async fn handle_pair_request(&mut self, sender: DeviceId, frame: &[u8]) -> Result<(), SyncError> {
        let identity = self.state.identity.clone();
        let mut accepted = None;
        for p in &mut self.pending {
            match p.accept(&identity, frame) {
                Ok(Some(done)) => {
                    accepted = Some(done);
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    self.reject(sender, e.to_string());
                    return Ok(());
                }
            }
        }
        let Some((device, accept_frame)) = accepted else {
            self.reject(sender, "pair request matches no open offer");
            return Ok(());
        };
        let known = self.state.devices.iter().any(|d| d.id == device.id && d.public == device.public);
        if !known {
            self.state.devices.retain(|d| d.id != device.id);
            self.state.devices.push(DeviceRecord {
                id: device.id,
                public: device.public,
                name: device.name.clone(),
                platform: device.platform.clone(),
                paired_at: now_millis(),
                last_seen: Some(now_millis()),
                acked: None,
                channel: device.channel.clone(),
            });
            self.save();
        }
        self.transport.authorize_peer(device.id).await?;
        self.transport.send(device.id, accept_frame).await?;
        if !known && let Some(rec) = self.state.devices.iter().find(|d| d.id == device.id) {
            let _ = self.events.send(HubEvent::DevicePaired { device: rec.info(), sas: device.sas });
        }
        Ok(())
    }

    async fn handle_message(&mut self, from: DeviceId, msg: SyncMessage) -> Result<(), SyncError> {
        match msg {
            SyncMessage::Hello { proto, min_proto, session, cursor, policy } => {
                if proto < MIN_PROTOCOL_VERSION || min_proto > PROTOCOL_VERSION {
                    let message = format!("hub speaks {MIN_PROTOCOL_VERSION}..={PROTOCOL_VERSION}, device {min_proto}..={proto}");
                    return self.send_to(from, &SyncMessage::Error { code: ErrorCode::UnsupportedVersion, message }).await;
                }
                let next = self.resume_point(cursor.as_ref(), &policy)?;
                self.sessions.insert(from, Session { id: session, policy, next, in_flight: VecDeque::new() });
                self.pump_device(from).await
            }
            SyncMessage::Ack { id } => {
                let mut committed = None;
                if let Some(s) = self.sessions.get_mut(&from) {
                    while let Some(f) = s.in_flight.front() {
                        if f.batch > id {
                            break;
                        }
                        if let Some(c) = s.in_flight.pop_front().and_then(|f| f.commits) {
                            committed = Some(c);
                        }
                    }
                }
                if let Some(c) = committed
                    && let Some(d) = self.state.devices.iter_mut().find(|d| d.id == from)
                {
                    d.acked = Some(c);
                    self.save();
                }
                self.pump_device(from).await
            }
            SyncMessage::Command { id, issued_at, command } => {
                let outcome = self.run_command(from, &id, issued_at, &command).await;
                self.send_to(from, &SyncMessage::CommandResult { id, outcome }).await?;
                self.pump_device(from).await
            }
            SyncMessage::Goodbye => {
                tracing::info!("a phone unpaired itself; forgetting it");
                self.revoke(from).await.map(|_| ())
            }
            SyncMessage::Ping { nonce } => self.send_to(from, &SyncMessage::Pong { nonce }).await,
            SyncMessage::Pong { .. } | SyncMessage::Unknown => Ok(()),
            other => {
                self.reject(from, format!("unexpected message from a device: {other:?}"));
                Ok(())
            }
        }
    }

    async fn run_command(&mut self, from: DeviceId, id: &str, issued_at: Millis, command: &Command) -> CommandOutcome {
        if let Some(r) = self.state.results.iter().find(|r| r.device == from && r.id == id) {
            return r.outcome.clone();
        }
        let sends = matches!(command, Command::SendMessage { .. } | Command::ApproveDraft { .. });
        let age = now_millis().saturating_sub(issued_at);
        let max_age = i64::try_from(self.config.send_command_max_age.as_millis()).unwrap_or(i64::MAX);
        let outcome = if sends && age > max_age {
            CommandOutcome::Failed {
                code: CommandError::InvalidState,
                message: "this send waited too long and was not sent".into(),
            }
        } else {
            let Some(info) = self.state.devices.iter().find(|d| d.id == from).map(DeviceRecord::info) else {
                return CommandOutcome::Failed { code: CommandError::Internal, message: "device vanished".into() };
            };
            // Saved before the command runs: if the Mac stops before the result is
            // saved, the next start knows this command may have run (see
            // `HubState::recover_interrupted`).
            let mark = InProgress { device: from, id: id.to_string(), sends };
            self.state.in_progress.retain(|c| !(c.device == from && c.id == id));
            self.state.in_progress.push(mark);
            if let Some(p) = &self.state_path
                && let Err(e) = self.state.save(p)
            {
                // Without the mark a crash could repeat a send; refuse to run it.
                self.state.in_progress.retain(|c| !(c.device == from && c.id == id));
                if sends {
                    tracing::warn!("could not save sync state before a send: {e}");
                    return CommandOutcome::Failed { code: CommandError::Internal, message: "the Mac could not save its state".into() };
                }
            }
            let outcome = self.handler.handle(&info, command).await;
            self.state.in_progress.retain(|c| !(c.device == from && c.id == id));
            outcome
        };
        self.state.results.push_back(CachedResult { device: from, id: id.to_string(), outcome: outcome.clone() });
        while self.state.results.len() > self.config.command_cache {
            self.state.results.pop_front();
        }
        self.save();
        let _ = self.events.send(HubEvent::CommandHandled { device: from, id: id.to_string(), outcome: outcome.clone() });
        outcome
    }

    fn log_state(&self) -> Result<birdsong_core::ChangeLogState, SyncError> {
        match self.store.change_log_state()? {
            Some(s) => Ok(s),
            None => Ok(self.store.enable_change_log()?),
        }
    }

    fn resume_point(&mut self, cursor: Option<&Cursor>, policy: &ReplicaPolicy) -> Result<Next, SyncError> {
        let log = self.log_state()?;
        if let Some(c) = cursor
            && c.epoch == log.epoch
            && c.seq >= log.floor
            && c.seq <= log.latest
        {
            return Ok(Next::Changes { cursor: c.clone(), announce: true });
        }
        self.plan_snapshot(policy)
    }

    fn plan_snapshot(&mut self, policy: &ReplicaPolicy) -> Result<Next, SyncError> {
        let log = self.log_state()?;
        let cutoff = policy.cutoff(now_millis());
        let mut items = VecDeque::from([SnapItem::Accounts]);
        if policy.include_drafts {
            items.push_back(SnapItem::Drafts);
        }
        let ids = self.store.recent_conversation_ids(cutoff, usize::try_from(policy.max_conversations).unwrap_or(500))?;
        items.extend(ids.into_iter().map(SnapItem::Conversation));
        let id = self.take_batch_id();
        Ok(Next::Snapshot(SnapshotRun { id, cursor: Cursor { epoch: log.epoch, seq: log.latest }, part: 0, items }))
    }

    /// Sends pending batches to every connected device and resends timed-out ones.
    pub async fn pump(&mut self) -> Result<(), SyncError> {
        let ids: Vec<DeviceId> = self.sessions.keys().copied().collect();
        for id in ids {
            self.pump_device(id).await?;
        }
        Ok(())
    }

    async fn pump_device(&mut self, id: DeviceId) -> Result<(), SyncError> {
        self.rewind_if_stalled(id)?;
        loop {
            let Some(session) = self.sessions.get(&id) else { return Ok(()) };
            if session.in_flight.len() >= self.config.window.max(1) {
                return Ok(());
            }
            let Some((msg, commits)) = self.next_batch_for(id)? else { return Ok(()) };
            let batch = match &msg {
                SyncMessage::Batch { id, .. } => *id,
                _ => 0,
            };
            if let Some(s) = self.sessions.get_mut(&id) {
                s.in_flight.push_back(InFlight { batch, commits, sent: Instant::now() });
            }
            if let Err(e) = self.send_to(id, &msg).await {
                // The phone will say Hello again when it is reachable.
                tracing::debug!("could not send batch to {id:?}: {e}");
                return Ok(());
            }
        }
    }

    fn rewind_if_stalled(&mut self, id: DeviceId) -> Result<(), SyncError> {
        let acked = self.state.devices.iter().find(|d| d.id == id).and_then(|d| d.acked.clone());
        let timeout = self.config.ack_timeout;
        let Some(s) = self.sessions.get_mut(&id) else { return Ok(()) };
        let stalled = s.in_flight.front().is_some_and(|f| f.sent.elapsed() > timeout);
        if !stalled {
            return Ok(());
        }
        s.in_flight.clear();
        let policy = s.policy.clone();
        let next = self.resume_point(acked.as_ref(), &policy)?;
        if let Some(s) = self.sessions.get_mut(&id) {
            s.next = next;
        }
        Ok(())
    }

    fn take_batch_id(&mut self) -> u64 {
        let id = self.next_batch;
        self.next_batch = self.next_batch.saturating_add(1);
        id
    }

    fn next_batch_for(&mut self, id: DeviceId) -> Result<Option<(SyncMessage, Option<Cursor>)>, SyncError> {
        let Some(mut session) = self.sessions.remove(&id) else { return Ok(None) };
        let out = self.build_batch(&mut session);
        self.sessions.insert(id, session);
        out
    }

    fn build_batch(&mut self, session: &mut Session) -> Result<Option<(SyncMessage, Option<Cursor>)>, SyncError> {
        let now = now_millis();
        let policy = session.policy.clone();
        match &mut session.next {
            Next::Snapshot(run) => {
                let mut records = Vec::new();
                let mut size = 0usize;
                while let Some(item) = run.items.front() {
                    let mut chunk = self.snapshot_item(item, &policy, now, run.cursor.seq)?;
                    let chunk_size: usize = chunk.iter().map(record_size).sum();
                    if !records.is_empty() && size.saturating_add(chunk_size) > self.config.batch_bytes {
                        break;
                    }
                    run.items.pop_front();
                    fit_to_frame(&mut chunk);
                    size = size.saturating_add(chunk_size);
                    records.append(&mut chunk);
                }
                let last = run.items.is_empty();
                let kind = BatchKind::Snapshot { snapshot: run.id, part: run.part, last };
                run.part = run.part.saturating_add(1);
                let cursor = run.cursor.clone();
                let batch = self.take_batch_id();
                if last {
                    session.next = Next::Changes { cursor: cursor.clone(), announce: false };
                }
                let commits = last.then(|| cursor.clone());
                Ok(Some((SyncMessage::Batch { id: batch, session: session.id, kind, records, cursor }, commits)))
            }
            Next::Changes { cursor, announce } => {
                let log = self.log_state()?;
                if cursor.epoch != log.epoch || cursor.seq < log.floor {
                    session.next = self.plan_snapshot(&policy)?;
                    return self.build_batch(session);
                }
                let changes = self.store.changes_since(cursor.seq, self.config.changes_per_batch)?;
                if changes.is_empty() && !*announce {
                    return Ok(None);
                }
                *announce = false;
                let from = cursor.clone();
                let mut records = Vec::new();
                let mut size = 0usize;
                let mut reached = cursor.seq;
                for change in &changes {
                    if !records.is_empty() && size > self.config.batch_bytes {
                        break;
                    }
                    reached = change.seq;
                    if let Some(r) = self.change_record(change, &policy, now)? {
                        size = size.saturating_add(record_size(&r));
                        records.push(r);
                    }
                }
                fit_to_frame(&mut records);
                let to = Cursor { epoch: from.epoch.clone(), seq: reached };
                *cursor = to.clone();
                let batch = self.take_batch_id();
                let msg = SyncMessage::Batch {
                    id: batch,
                    session: session.id,
                    kind: BatchKind::Changes { from },
                    records,
                    cursor: to.clone(),
                };
                Ok(Some((msg, Some(to))))
            }
        }
    }

    fn snapshot_item(&self, item: &SnapItem, policy: &ReplicaPolicy, now: Millis, seq: i64) -> Result<Vec<Record>, SyncError> {
        let up = |entity| Record::Upsert { seq, entity };
        Ok(match item {
            SnapItem::Accounts => self.store.accounts()?.iter().map(|a| up(Entity::Account(convert::account(a)))).collect(),
            SnapItem::Drafts => {
                let cutoff = policy.cutoff(now);
                self.store
                    .outbox(None)?
                    .iter()
                    .filter(|d| {
                        matches!(d.status, OutboxStatus::Pending | OutboxStatus::Approved | OutboxStatus::Failed)
                            || d.created_at >= cutoff
                    })
                    .map(|d| up(Entity::Draft(convert::draft(d))))
                    .collect()
            }
            SnapItem::Conversation(id) => {
                let Some(conv) = self.store.conversations_by_ids(std::slice::from_ref(id))?.into_iter().next() else {
                    return Ok(Vec::new());
                };
                let limit = usize::try_from(policy.max_messages_per_conversation).unwrap_or(200);
                let msgs = self.store.messages_since(id, policy.cutoff(now), limit)?;
                let mut out = vec![up(Entity::Conversation(convert::conversation(&conv)))];
                out.extend(msgs.iter().map(|m| up(Entity::Message(convert::message(m, policy)))));
                out
            }
        })
    }

    fn change_record(&self, change: &Change, policy: &ReplicaPolicy, now: Millis) -> Result<Option<Record>, SyncError> {
        let kind = match change.kind {
            ChangeKind::Account => EntityKind::Account,
            ChangeKind::Conversation => EntityKind::Conversation,
            ChangeKind::Message => EntityKind::Message,
            ChangeKind::Outbox => EntityKind::Draft,
        };
        if kind == EntityKind::Draft && !policy.include_drafts {
            return Ok(None);
        }
        let seq = change.seq;
        let gone = Record::Delete { seq, kind, id: change.entity_id.clone() };
        if change.deleted {
            return Ok(Some(gone));
        }
        let id = &change.entity_id;
        let entity = match change.kind {
            ChangeKind::Account => self.store.accounts()?.iter().find(|a| &a.id == id).map(|a| Entity::Account(convert::account(a))),
            ChangeKind::Conversation => self
                .store
                .conversations_by_ids(std::slice::from_ref(id))?
                .first()
                .map(|c| Entity::Conversation(convert::conversation(c))),
            ChangeKind::Message => match self.store.message(id)? {
                // Too old for the phone: skip it rather than send it.
                Some(m) if m.sent_at < policy.cutoff(now) => return Ok(None),
                Some(m) => Some(Entity::Message(convert::message(&m, policy))),
                None => None,
            },
            ChangeKind::Outbox => self.store.outbox_item(id)?.map(|d| Entity::Draft(convert::draft(&d))),
        };
        Ok(Some(entity.map(|entity| Record::Upsert { seq, entity }).unwrap_or(gone)))
    }

    /// Drops change-log rows every active device has confirmed. Devices not seen for
    /// `stale_device_after`, or with no cursor in this epoch, will get a snapshot and
    /// do not hold the log back.
    pub fn compact(&self) -> Result<usize, SyncError> {
        let Some(log) = self.store.change_log_state()? else { return Ok(0) };
        let stale = i64::try_from(self.config.stale_device_after.as_millis()).unwrap_or(i64::MAX);
        let now = now_millis();
        let through = self
            .state
            .devices
            .iter()
            .filter(|d| d.last_seen.is_some_and(|t| now.saturating_sub(t) < stale))
            .filter_map(|d| d.acked.as_ref())
            .filter(|c| c.epoch == log.epoch)
            .map(|c| c.seq)
            .min()
            .unwrap_or(log.latest);
        Ok(self.store.compact_change_log(through)?)
    }

    /// Runs the hub until `control` closes: handles frames, pumps changes every
    /// `poll` and compacts the log every ten minutes.
    pub async fn run(mut self, mut control: mpsc::Receiver<HubControl>, poll: Duration) {
        let mut tick = tokio::time::interval(poll);
        let mut compact = tokio::time::interval(Duration::from_secs(600));
        let transport = self.transport.clone();
        loop {
            tokio::select! {
                inbound = transport.recv() => {
                    let Some(inbound) = inbound else { break };
                    if let Err(e) = self.handle_frame(inbound.from, &inbound.frame).await {
                        tracing::warn!("sync: {e}");
                    }
                }
                _ = tick.tick() => {
                    if let Err(e) = self.pump().await {
                        tracing::warn!("sync pump: {e}");
                    }
                }
                _ = compact.tick() => {
                    if let Err(e) = self.compact() {
                        tracing::warn!("sync compaction: {e}");
                    }
                }
                ctl = control.recv() => match ctl {
                    None => break,
                    Some(HubControl::StartPairing { relay_url, p2p_hint, ttl, reply }) => {
                        let _ = reply.send(self.start_pairing(relay_url, p2p_hint, ttl).await);
                    }
                    Some(HubControl::CancelPairing) => self.cancel_pairing().await,
                    Some(HubControl::Revoke { device, reply }) => {
                        let _ = reply.send(self.revoke(device).await);
                    }
                    Some(HubControl::Devices { reply }) => {
                        let _ = reply.send(self.devices());
                    }
                    Some(HubControl::Nudge) => {
                        let _ = self.pump().await;
                    }
                },
            }
        }
    }
}

/// Requests to a hub running in its own task ([`Hub::run`]).
pub enum HubControl {
    StartPairing {
        relay_url: Option<String>,
        p2p_hint: Option<String>,
        ttl: Duration,
        reply: oneshot::Sender<Result<PairingOffer, SyncError>>,
    },
    /// Close every open pairing offer now.
    CancelPairing,
    Revoke {
        device: DeviceId,
        reply: oneshot::Sender<Result<bool, SyncError>>,
    },
    Devices {
        reply: oneshot::Sender<Vec<DeviceInfo>>,
    },
    /// The store changed; push now instead of at the next poll.
    Nudge,
}

fn record_size(r: &Record) -> usize {
    serde_json::to_vec(r).map(|v| v.len()).unwrap_or(0)
}

/// Shortens message bodies until the records fit in one frame. Only matters for a
/// conversation whose messages alone exceed the frame limit.
fn fit_to_frame(records: &mut [Record]) {
    let budget = crate::frame::MAX_PAYLOAD_LEN.saturating_sub(4096);
    let mut total: usize = records.iter().map(record_size).sum();
    let mut cap = 4096usize;
    while total > budget && cap >= 64 {
        for r in records.iter_mut() {
            if let Record::Upsert { entity: Entity::Message(m), .. } = r
                && m.body.len() > cap
            {
                convert::truncate(&mut m.body, cap);
                m.truncated = true;
            }
        }
        total = records.iter().map(record_size).sum();
        cap /= 4;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use ::core::prelude::v1::test;

    fn dev(n: u8) -> DeviceId {
        DeviceId([n; 16])
    }

    #[test]
    fn interrupted_sends_are_settled_and_other_commands_rerun() {
        let mut s = HubState::new().unwrap();
        s.in_progress = vec![
            InProgress { device: dev(1), id: "send".into(), sends: true },
            InProgress { device: dev(1), id: "read".into(), sends: false },
        ];
        // Saved and loaded again, as after a crash.
        let mut s: HubState = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(s.recover_interrupted(16), 1);
        assert!(s.in_progress.is_empty());
        assert_eq!(s.results.len(), 1);
        let r = s.results.front().unwrap();
        assert_eq!((r.device, r.id.as_str()), (dev(1), "send"));
        assert!(matches!(r.outcome, CommandOutcome::Failed { code: CommandError::OutcomeUnknown, .. }));
        // Nothing is left to settle the second time.
        assert_eq!(s.recover_interrupted(16), 0);
    }

    #[test]
    fn a_send_with_a_saved_result_keeps_it() {
        let mut s = HubState::new().unwrap();
        s.results.push_back(CachedResult { device: dev(2), id: "x".into(), outcome: CommandOutcome::Done { detail: None } });
        s.in_progress.push(InProgress { device: dev(2), id: "x".into(), sends: true });
        assert_eq!(s.recover_interrupted(16), 0);
        assert_eq!(s.results.front().unwrap().outcome, CommandOutcome::Done { detail: None });
    }

    #[test]
    fn old_state_files_without_the_field_still_load() {
        let s = HubState::new().unwrap();
        let mut v = serde_json::to_value(&s).unwrap();
        v.as_object_mut().unwrap().remove("in_progress");
        let back: HubState = serde_json::from_value(v).unwrap();
        assert!(back.in_progress.is_empty());
    }
}
