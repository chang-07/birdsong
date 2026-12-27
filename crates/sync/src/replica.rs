//! The phone side: a replica of the hub's data and a client that keeps it in sync
//! and sends commands back.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::crypto::{DeviceId, Identity, PublicIdentity};
use crate::error::SyncError;
use crate::frame::{FrameHeader, FrameKind, SecureChannel};
use crate::pairing::{PairingOffer, PhonePairing};
use crate::protocol::*;
use crate::state_file;
use crate::transport::{ConnectionState, Transport, TransportEvent};

/// Where the phone keeps synced data. Each call is one batch and should be atomic
/// (one SQLite transaction in a real app), so a crash never leaves half a batch.
pub trait ReplicaStore: Send {
    /// The cursor of the last fully applied batch.
    fn cursor(&self) -> Option<Cursor>;

    /// Applies part of a snapshot. `first` starts a new snapshot; `last` ends it: the
    /// store then drops every entity this snapshot did not name and sets `cursor`.
    /// Snapshot records replace what is stored whatever their `seq`.
    fn apply_snapshot_part(
        &mut self,
        snapshot: u64,
        first: bool,
        last: bool,
        records: &[Record],
        cursor: &Cursor,
    ) -> Result<(), SyncError>;

    /// Applies incremental records (skipping any older than what is stored for that
    /// entity) and sets `cursor`.
    fn apply_changes(&mut self, records: &[Record], cursor: &Cursor) -> Result<(), SyncError>;

    /// Trims data outside the policy (old messages, too many per conversation).
    fn compact(&mut self, policy: &ReplicaPolicy, now: Millis) -> Result<(), SyncError>;

    /// Forgets everything, cursor included (after the device is unpaired).
    fn clear(&mut self) -> Result<(), SyncError>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    seq: i64,
    entity: Entity,
    #[serde(default)]
    snapshot: Option<u64>,
}

/// A replica in memory, for tests and as a reference for real implementations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryReplica {
    cursor: Option<Cursor>,
    entities: HashMap<String, Stored>,
}

fn key(kind: EntityKind, id: &str) -> String {
    format!("{kind:?}:{id}")
}

impl MemoryReplica {
    pub fn new() -> Self {
        Self::default()
    }

    fn all(&self) -> impl Iterator<Item = &Entity> {
        self.entities.values().map(|s| &s.entity)
    }

    pub fn len(&self) -> usize {
        self.entities.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    pub fn accounts(&self) -> Vec<AccountRecord> {
        let mut v: Vec<_> = self.all().filter_map(|e| if let Entity::Account(a) = e { Some(a.clone()) } else { None }).collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    /// Conversations, most recent first.
    pub fn conversations(&self) -> Vec<ConversationRecord> {
        let mut v: Vec<_> =
            self.all().filter_map(|e| if let Entity::Conversation(c) = e { Some(c.clone()) } else { None }).collect();
        v.sort_by(|a, b| b.last_activity.cmp(&a.last_activity).then(a.id.cmp(&b.id)));
        v
    }

    pub fn conversation(&self, id: &str) -> Option<ConversationRecord> {
        match self.entities.get(&key(EntityKind::Conversation, id)).map(|s| &s.entity) {
            Some(Entity::Conversation(c)) => Some(c.clone()),
            _ => None,
        }
    }

    /// Messages of a conversation, oldest first.
    pub fn messages(&self, conversation_id: &str) -> Vec<MessageRecord> {
        let mut v: Vec<_> = self
            .all()
            .filter_map(|e| match e {
                Entity::Message(m) if m.conversation_id == conversation_id => Some(m.clone()),
                _ => None,
            })
            .collect();
        v.sort_by(|a, b| a.sent_at.cmp(&b.sent_at).then(a.id.cmp(&b.id)));
        v
    }

    pub fn message(&self, id: &str) -> Option<MessageRecord> {
        match self.entities.get(&key(EntityKind::Message, id)).map(|s| &s.entity) {
            Some(Entity::Message(m)) => Some(m.clone()),
            _ => None,
        }
    }

    pub fn drafts(&self) -> Vec<DraftRecord> {
        let mut v: Vec<_> = self.all().filter_map(|e| if let Entity::Draft(d) = e { Some(d.clone()) } else { None }).collect();
        v.sort_by_key(|d| std::cmp::Reverse(d.created_at));
        v
    }

    fn upsert(&mut self, seq: i64, entity: &Entity, snapshot: Option<u64>, force: bool) {
        let k = key(entity.kind(), entity.id());
        if !force && self.entities.get(&k).is_some_and(|s| s.seq > seq) {
            return;
        }
        self.entities.insert(k, Stored { seq, entity: entity.clone(), snapshot });
    }

    fn delete(&mut self, seq: i64, kind: EntityKind, id: &str, force: bool) {
        let k = key(kind, id);
        if !force && self.entities.get(&k).is_some_and(|s| s.seq > seq) {
            return;
        }
        self.entities.remove(&k);
    }
}

impl ReplicaStore for MemoryReplica {
    fn cursor(&self) -> Option<Cursor> {
        self.cursor.clone()
    }

    fn apply_snapshot_part(
        &mut self,
        snapshot: u64,
        first: bool,
        last: bool,
        records: &[Record],
        cursor: &Cursor,
    ) -> Result<(), SyncError> {
        if first {
            // Until the snapshot completes the old cursor is void.
            self.cursor = None;
        }
        for r in records {
            match r {
                Record::Upsert { seq, entity } => self.upsert(*seq, entity, Some(snapshot), true),
                Record::Delete { seq, kind, id } => self.delete(*seq, *kind, id, true),
            }
        }
        if last {
            self.entities.retain(|_, s| s.snapshot == Some(snapshot));
            for s in self.entities.values_mut() {
                s.snapshot = None;
            }
            self.cursor = Some(cursor.clone());
        }
        Ok(())
    }

    fn apply_changes(&mut self, records: &[Record], cursor: &Cursor) -> Result<(), SyncError> {
        for r in records {
            match r {
                Record::Upsert { seq, entity } => self.upsert(*seq, entity, None, false),
                Record::Delete { seq, kind, id } => self.delete(*seq, *kind, id, false),
            }
        }
        self.cursor = Some(cursor.clone());
        Ok(())
    }

    fn compact(&mut self, policy: &ReplicaPolicy, now: Millis) -> Result<(), SyncError> {
        let cutoff = policy.cutoff(now);
        let mut per_conv: BTreeMap<String, Vec<(Millis, String)>> = BTreeMap::new();
        for (k, s) in &self.entities {
            if let Entity::Message(m) = &s.entity {
                per_conv.entry(m.conversation_id.clone()).or_default().push((m.sent_at, k.clone()));
            }
        }
        let keep = usize::try_from(policy.max_messages_per_conversation).unwrap_or(usize::MAX);
        let mut drop = Vec::new();
        for (_, mut msgs) in per_conv {
            msgs.sort_by_key(|m| std::cmp::Reverse(m.0));
            for (i, (at, k)) in msgs.into_iter().enumerate() {
                if i >= keep || at < cutoff {
                    drop.push(k);
                }
            }
        }
        let max_convs = usize::try_from(policy.max_conversations).unwrap_or(usize::MAX);
        drop.extend(self.conversations().into_iter().skip(max_convs).map(|c| key(EntityKind::Conversation, &c.id)));
        for k in drop {
            self.entities.remove(&k);
        }
        Ok(())
    }

    fn clear(&mut self) -> Result<(), SyncError> {
        self.entities.clear();
        self.cursor = None;
        Ok(())
    }
}

/// The hub as a paired phone stores it. Holds the link keys: keep it in the
/// Keychain (iOS) or a 0600 file ([`PhoneState::save`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubLink {
    pub id: DeviceId,
    pub public: PublicIdentity,
    pub name: String,
    pub relay_url: Option<String>,
    pub p2p_hint: Option<String>,
    pub paired_at: Millis,
    channel: SecureChannel,
}

impl HubLink {
    /// A copy of the link's channel, for tests that forge or replay frames.
    #[doc(hidden)]
    pub fn channel_for_tests(&self) -> SecureChannel {
        self.channel.clone()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhoneState {
    pub identity: Identity,
    pub hub: Option<HubLink>,
}

impl PhoneState {
    pub fn new() -> Result<Self, SyncError> {
        Ok(Self { identity: Identity::generate()?, hub: None })
    }

    pub fn load_or_create(path: &Path) -> Result<Self, SyncError> {
        match state_file::load(path)? {
            Some(s) => Ok(s),
            None => Self::new(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), SyncError> {
        state_file::save(path, self)
    }
}

fn now_millis() -> Millis {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Pairs with a hub from a scanned offer: sends the request through `transport` and
/// waits up to `timeout` for the hub's accept. Returns the link and the 6-digit code.
pub async fn pair<T: Transport + ?Sized>(
    transport: &T,
    identity: &Identity,
    offer: PairingOffer,
    device_name: &str,
    platform: &str,
    timeout: Duration,
) -> Result<(HubLink, String), SyncError> {
    let slot = offer.slot()?;
    let hub_id = offer.hub.device_id();
    let (pairing, frame) = PhonePairing::start(offer, identity, device_name, platform)?;
    transport.send_pairing(hub_id, &slot, frame).await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let inbound = tokio::time::timeout_at(deadline, transport.recv())
            .await
            .map_err(|_| SyncError::Pairing("the Mac did not answer in time".into()))?
            .ok_or(SyncError::Transport(crate::transport::TransportError::Closed))?;
        let is_accept = FrameHeader::parse(&inbound.frame).is_ok_and(|h| h.kind == FrameKind::PairAccept);
        if inbound.from != hub_id || !is_accept {
            continue;
        }
        let hub = pairing.finish(&inbound.frame)?;
        let link = HubLink {
            id: hub.id,
            public: hub.public,
            name: hub.name,
            relay_url: hub.relay_url,
            p2p_hint: hub.p2p_hint,
            paired_at: now_millis(),
            channel: hub.channel,
        };
        return Ok((link, hub.sas));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneEvent {
    /// The replica reached `cursor`. `snapshot` is true when a snapshot completed.
    Synced { cursor: Cursor, snapshot: bool, records: usize },
    CommandResult { id: String, outcome: CommandOutcome },
    /// The hub unpaired this phone; the replica was wiped.
    Revoked,
    HubError { code: ErrorCode, message: String },
}

struct PendingCommand {
    message: SyncMessage,
    last_sent: Option<Instant>,
}

pub struct PhoneClient<R: ReplicaStore, T: Transport> {
    link: HubLink,
    replica: R,
    transport: Arc<T>,
    policy: ReplicaPolicy,
    pending: BTreeMap<String, PendingCommand>,
    /// The snapshot being received and the next part expected.
    snapshot: Option<(u64, u32)>,
    /// The session of our last Hello. Batches stamped with another session answer an
    /// older Hello and are ignored.
    session: u64,
    revoked: bool,
    events: broadcast::Sender<PhoneEvent>,
    /// Where to save the link (its replay counters) after changes.
    state_path: Option<(PathBuf, Identity)>,
}

impl<R: ReplicaStore, T: Transport> PhoneClient<R, T> {
    pub fn new(link: HubLink, replica: R, transport: Arc<T>, policy: ReplicaPolicy) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            link,
            replica,
            transport,
            policy,
            pending: BTreeMap::new(),
            snapshot: None,
            session: 0,
            revoked: false,
            events,
            state_path: None,
        }
    }

    /// Saves the link with `identity` to `path` whenever it changes.
    pub fn persist_to(&mut self, path: PathBuf, identity: Identity) {
        self.state_path = Some((path, identity));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<PhoneEvent> {
        self.events.subscribe()
    }

    pub fn replica(&self) -> &R {
        &self.replica
    }

    pub fn link(&self) -> &HubLink {
        &self.link
    }

    pub fn is_revoked(&self) -> bool {
        self.revoked
    }

    pub fn pending_commands(&self) -> usize {
        self.pending.len()
    }

    fn save(&self) {
        if let Some((path, identity)) = &self.state_path {
            let state = PhoneState { identity: identity.clone(), hub: (!self.revoked).then(|| self.link.clone()) };
            if let Err(e) = state.save(path) {
                tracing::warn!("could not save phone sync state: {e}");
            }
        }
    }

    async fn send(&mut self, msg: &SyncMessage) -> Result<(), SyncError> {
        let frame = self.link.channel.seal(&msg.to_bytes()?)?;
        self.transport.send(self.link.id, frame).await?;
        Ok(())
    }

    /// Tells the hub that the person unpaired this phone, so the hub forgets it.
    /// Best effort: `Ok` means the transport took the frame. The phone wipes its own
    /// data either way.
    pub async fn goodbye(&mut self) -> Result<(), SyncError> {
        if self.revoked {
            return Ok(());
        }
        self.send(&SyncMessage::Goodbye).await
    }

    /// Says where the replica stands and resends unanswered commands. Call on every
    /// (re)connect; [`PhoneClient::run`] does.
    pub async fn hello(&mut self) -> Result<(), SyncError> {
        if self.revoked {
            return Ok(());
        }
        self.session = u64::from_be_bytes(crate::crypto::random_bytes()?);
        self.snapshot = None;
        let hello = SyncMessage::Hello {
            proto: PROTOCOL_VERSION,
            min_proto: MIN_PROTOCOL_VERSION,
            session: self.session,
            cursor: self.replica.cursor(),
            policy: self.policy.clone(),
        };
        self.send(&hello).await?;
        self.resend_commands(Duration::ZERO).await;
        Ok(())
    }

    async fn resend_commands(&mut self, older_than: Duration) {
        let due: Vec<SyncMessage> = self
            .pending
            .values_mut()
            .filter(|p| p.last_sent.is_none_or(|t| t.elapsed() >= older_than))
            .map(|p| {
                p.last_sent = Some(Instant::now());
                p.message.clone()
            })
            .collect();
        for m in due {
            if let Err(e) = self.send(&m).await {
                tracing::debug!("command not sent yet: {e}");
                break;
            }
        }
    }

    /// Queues a command and tries to send it now. It is resent on every reconnect
    /// until its result arrives. Returns the command id.
    pub async fn send_command(&mut self, command: Command) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let message = SyncMessage::Command { id: id.clone(), issued_at: now_millis(), command };
        let sent = self.send(&message).await.is_ok();
        self.pending.insert(id.clone(), PendingCommand { message, last_sent: sent.then(Instant::now) });
        id
    }

    /// Like [`PhoneClient::send_command`], with an id and issue time the caller
    /// chose. A phone that keeps its own command queue uses its stable queue ids, so
    /// a command resent after an app restart is still carried out once. A command
    /// already pending under `id` is not queued twice.
    pub async fn send_command_with_id(&mut self, id: String, issued_at: Millis, command: Command) {
        if self.pending.contains_key(&id) {
            return;
        }
        let message = SyncMessage::Command { id: id.clone(), issued_at, command };
        let sent = self.send(&message).await.is_ok();
        self.pending.insert(id, PendingCommand { message, last_sent: sent.then(Instant::now) });
    }

    /// Whether a command with this id waits for its result.
    pub fn is_pending(&self, id: &str) -> bool {
        self.pending.contains_key(id)
    }

    /// Resends commands with no result whose last send is 30 seconds old or more.
    /// [`PhoneClient::run`] does this on its own; a caller with its own loop calls it.
    pub async fn retry_commands(&mut self) {
        self.resend_commands(Duration::from_secs(30)).await;
    }

    fn emit(&self, e: PhoneEvent, out: &mut Vec<PhoneEvent>) {
        let _ = self.events.send(e.clone());
        out.push(e);
    }

    /// Handles one inbound frame and returns what happened. Frames that fail
    /// authentication or replay a counter are errors (`BadFrame`); drop them.
    pub async fn handle_frame(&mut self, from: DeviceId, frame: &[u8]) -> Result<Vec<PhoneEvent>, SyncError> {
        if from != self.link.id {
            return Err(SyncError::UnknownPeer(from));
        }
        let plain = self.link.channel.open(frame)?;
        let msg = SyncMessage::from_bytes(&plain)?;
        let mut out = Vec::new();
        match msg {
            SyncMessage::Batch { id, session, kind, records, cursor } => {
                if session == self.session {
                    self.handle_batch(id, kind, &records, cursor, &mut out).await?;
                }
            }
            SyncMessage::CommandResult { id, outcome } => {
                if self.pending.remove(&id).is_some() {
                    self.emit(PhoneEvent::CommandResult { id, outcome }, &mut out);
                }
            }
            SyncMessage::Revoked => {
                self.revoked = true;
                self.pending.clear();
                self.replica.clear()?;
                self.save();
                self.emit(PhoneEvent::Revoked, &mut out);
            }
            SyncMessage::Error { code, message } => self.emit(PhoneEvent::HubError { code, message }, &mut out),
            SyncMessage::Ping { nonce } => self.send(&SyncMessage::Pong { nonce }).await?,
            _ => {}
        }
        self.save();
        Ok(out)
    }

    async fn handle_batch(
        &mut self,
        id: u64,
        kind: BatchKind,
        records: &[Record],
        cursor: Cursor,
        out: &mut Vec<PhoneEvent>,
    ) -> Result<(), SyncError> {
        let applied = match kind {
            BatchKind::Snapshot { snapshot, part, last } => {
                let expected = match self.snapshot {
                    _ if part == 0 => true,
                    Some((s, p)) => s == snapshot && p == part,
                    None => false,
                };
                if expected {
                    self.replica.apply_snapshot_part(snapshot, part == 0, last, records, &cursor)?;
                    self.snapshot = if last { None } else { Some((snapshot, part.saturating_add(1))) };
                    if last {
                        self.replica.compact(&self.policy, now_millis())?;
                        self.emit(PhoneEvent::Synced { cursor, snapshot: true, records: records.len() }, out);
                    }
                }
                expected
            }
            BatchKind::Changes { from } => {
                let expected = self.snapshot.is_none() && self.replica.cursor().as_ref() == Some(&from);
                if expected {
                    self.replica.apply_changes(records, &cursor)?;
                    self.emit(PhoneEvent::Synced { cursor, snapshot: false, records: records.len() }, out);
                }
                expected
            }
        };
        if applied {
            self.send(&SyncMessage::Ack { id }).await?;
        } else {
            // A batch of this session is missing: ask again from where we are. The new
            // session makes the rest of this one's batches be ignored.
            self.hello().await?;
        }
        Ok(())
    }

    /// Runs the client until the transport closes or the hub revokes this phone.
    /// Sends `Hello` on every reconnect, retries unanswered commands every 30 s and
    /// trims the replica to the policy every hour.
    pub async fn run(mut self) -> Self {
        let mut events = self.transport.subscribe();
        let transport = self.transport.clone();
        if transport.state() == ConnectionState::Connected {
            let _ = self.hello().await;
        }
        let mut retry = tokio::time::interval(Duration::from_secs(30));
        retry.tick().await;
        let mut trim = tokio::time::interval(Duration::from_secs(3600));
        trim.tick().await;
        while !self.revoked {
            tokio::select! {
                inbound = transport.recv() => {
                    let Some(inbound) = inbound else { break };
                    if let Err(e) = self.handle_frame(inbound.from, &inbound.frame).await {
                        tracing::debug!("dropped frame: {e}");
                    }
                }
                ev = events.recv() => match ev {
                    Ok(TransportEvent::State(ConnectionState::Connected)) => { let _ = self.hello().await; }
                    Ok(TransportEvent::State(ConnectionState::Closed)) | Err(broadcast::error::RecvError::Closed) => break,
                    _ => {}
                },
                _ = retry.tick() => self.resend_commands(Duration::from_secs(30)).await,
                _ = trim.tick() => {
                    if let Err(e) = self.replica.compact(&self.policy, now_millis()) {
                        tracing::warn!("replica compaction failed: {e}");
                    }
                }
            }
        }
        self
    }
}
