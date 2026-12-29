//! `birdsong_sync::replica::ReplicaStore` over the phone's SQLite replica.
//!
//! Records from the Mac are written into the same tables `birdsong-core` uses
//! (`accounts`, `conversations`, `messages`, `outbox`), so every read in this
//! crate works on synced data unchanged. Two phone-only tables keep the sync
//! bookkeeping:
//!
//! - `mobile_sync_entities`: the hub's `seq` for each entity the replica holds,
//!   so an older change never overwrites a newer one, and the snapshot that
//!   last named it, so a finished snapshot can drop everything it did not name.
//! - `mobile_sync_meta`: the cursor, the last sync time and the sync settings.
//!
//! Each batch is one SQLite transaction and goes through
//! [`BirdsongReplica::apply_remote`], so queued read, archive and mute commands
//! stay applied on screen and listeners hear what changed.

use std::collections::BTreeSet;
use std::sync::Arc;

use birdsong_core::{Attachment, MailEnvelope, Store};
use birdsong_sync::SyncError;
use birdsong_sync::protocol::{
    AccountRecord, ConversationRecord, Cursor, DraftRecord, Entity, EntityKind, MessageRecord, Millis, ReceiptState,
    Record, ReplicaPolicy,
};
use birdsong_sync::replica::ReplicaStore;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::types::{MobileError, MobileResult, StoreChange};
use crate::BirdsongReplica;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mobile_sync_entities (
  kind     TEXT NOT NULL,
  id       TEXT NOT NULL,
  seq      INTEGER NOT NULL,
  snapshot INTEGER,
  PRIMARY KEY (kind, id)
);
CREATE TABLE IF NOT EXISTS mobile_sync_meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
";

const CURSOR_KEY: &str = "cursor";

pub(crate) fn install(store: &Store) -> MobileResult<()> {
    store.write(|c| Ok(c.execute_batch(SCHEMA)?))?;
    Ok(())
}

pub(crate) fn meta(store: &Store, key: &str) -> MobileResult<Option<String>> {
    Ok(store.read(|c| {
        Ok(c.prepare_cached("SELECT value FROM mobile_sync_meta WHERE key = ?1")?
            .query_row([key], |r| r.get(0))
            .optional()?)
    })?)
}

pub(crate) fn set_meta(store: &Store, key: &str, value: Option<&str>) -> MobileResult<()> {
    store.write(|c| {
        match value {
            Some(v) => c.execute(
                "INSERT INTO mobile_sync_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, v],
            )?,
            None => c.execute("DELETE FROM mobile_sync_meta WHERE key = ?1", [key])?,
        };
        Ok(())
    })?;
    Ok(())
}

/// Deletes every synced row and the sync bookkeeping (cursor, entity seqs, last
/// sync time). Settings (mode, relay URL) stay. `commands` also empties the
/// command queue.
pub(crate) fn wipe(c: &mut Connection, with_commands: bool) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    tx.execute_batch(
        "DELETE FROM messages;
         DELETE FROM conversations;
         DELETE FROM outbox;
         DELETE FROM accounts;
         DELETE FROM mobile_sync_entities;
         DELETE FROM mobile_sync_meta WHERE key IN ('cursor', 'last_sync');",
    )?;
    if with_commands {
        tx.execute("DELETE FROM mobile_commands", [])?;
    }
    tx.commit()
}

fn kind_str(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Account => "account",
        EntityKind::Conversation => "conversation",
        EntityKind::Message => "message",
        EntityKind::Draft => "draft",
        EntityKind::Event => "event",
    }
}

fn table(kind: EntityKind) -> Option<&'static str> {
    match kind {
        EntityKind::Account => Some("accounts"),
        EntityKind::Conversation => Some("conversations"),
        EntityKind::Message => Some("messages"),
        EntityKind::Draft => Some("outbox"),
        // Calendar events are not kept on the phone in v1.
        EntityKind::Event => None,
    }
}

/// Parents before children for upserts, children before parents for deletes, so
/// foreign keys hold inside a batch whatever order the change log had.
fn upsert_rank(kind: EntityKind) -> u8 {
    match kind {
        EntityKind::Account => 0,
        EntityKind::Conversation => 1,
        EntityKind::Message => 2,
        EntityKind::Draft => 3,
        EntityKind::Event => 4,
    }
}

fn ordered(records: &[Record]) -> Vec<&Record> {
    let mut v: Vec<&Record> = records.iter().collect();
    v.sort_by_key(|r| match r {
        Record::Upsert { entity, .. } => (0u8, upsert_rank(entity.kind())),
        Record::Delete { kind, .. } => (1u8, 4 - upsert_rank(*kind).min(4)),
    });
    v
}

fn is_constraint(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation)
}

fn upsert_account(tx: &Transaction, a: &AccountRecord) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO accounts (id, kind, label, self_handle, color) VALUES (?1, ?2, ?3, '', ?4)
         ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, label = excluded.label, color = excluded.color",
    )?
    .execute(params![a.id, a.kind, a.label, a.color_hex])?;
    Ok(())
}

fn upsert_conversation(tx: &Transaction, c: &ConversationRecord) -> rusqlite::Result<()> {
    let participants = serde_json::to_string(&c.participants).unwrap_or_else(|_| "[]".into());
    tx.prepare_cached(
        "INSERT INTO conversations (id, account_id, kind, external_id, title, participants, last_activity, archived, muted)
         VALUES (?1, ?2, ?3, ?1, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET account_id = excluded.account_id, kind = excluded.kind, title = excluded.title,
           participants = excluded.participants, last_activity = excluded.last_activity,
           archived = excluded.archived, muted = excluded.muted",
    )?
    .execute(params![c.id, c.account_id, c.kind, c.title, participants, c.last_activity, c.archived, c.muted])?;
    Ok(())
}

fn upsert_message(tx: &Transaction, m: &MessageRecord) -> rusqlite::Result<()> {
    let attachments: Vec<Attachment> = m
        .attachments
        .iter()
        .map(|a| Attachment { filename: a.filename.clone(), mime_type: a.mime_type.clone(), size: a.size, ..Default::default() })
        .collect();
    let attachments = serde_json::to_string(&attachments).unwrap_or_else(|_| "[]".into());
    let reactions = serde_json::to_string(&m.reactions).unwrap_or_else(|_| "[]".into());
    // The protocol says only how far a receipt got, not when; the send time stands in.
    let at = m.sent_at.max(1);
    let (delivered_at, read_at) = match m.receipt {
        ReceiptState::None => (0, 0),
        ReceiptState::Delivered => (at, 0),
        ReceiptState::Read => (at, at),
    };
    tx.prepare_cached(
        "INSERT INTO messages (id, conversation_id, account_id, external_id, sender_name, sender_handle, sent_at,
                               subject, body, outbound, read, attachments, reactions, delivered_at, read_at)
         VALUES (?1, ?2, ?3, ?1, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(id) DO UPDATE SET conversation_id = excluded.conversation_id, account_id = excluded.account_id,
           sender_name = excluded.sender_name, sender_handle = excluded.sender_handle, sent_at = excluded.sent_at,
           subject = excluded.subject, body = excluded.body, outbound = excluded.outbound, read = excluded.read,
           attachments = excluded.attachments, reactions = excluded.reactions,
           delivered_at = excluded.delivered_at, read_at = excluded.read_at",
    )?
    .execute(params![
        m.id,
        m.conversation_id,
        m.account_id,
        m.sender_name,
        m.sender_handle,
        m.sent_at,
        m.subject,
        m.body,
        m.outbound,
        m.read,
        attachments,
        reactions,
        delivered_at,
        read_at
    ])?;
    Ok(())
}

fn upsert_draft(tx: &Transaction, d: &DraftRecord) -> rusqlite::Result<()> {
    let envelope = (!d.to.is_empty() || d.subject.is_some()).then(|| MailEnvelope {
        to: d.to.clone(),
        subject: d.subject.clone().unwrap_or_default(),
        ..Default::default()
    });
    let envelope = envelope.and_then(|e| serde_json::to_string(&e).ok());
    tx.prepare_cached(
        "INSERT INTO outbox (id, account_id, conversation_id, conversation_external_id, conversation_title, network,
                             body, status, created_by, created_at, error, envelope)
         VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(id) DO UPDATE SET account_id = excluded.account_id, conversation_id = excluded.conversation_id,
           conversation_title = excluded.conversation_title, network = excluded.network, body = excluded.body,
           status = excluded.status, created_by = excluded.created_by, created_at = excluded.created_at,
           error = excluded.error, envelope = excluded.envelope",
    )?
    .execute(params![
        d.id,
        d.account_id,
        d.conversation_id,
        d.conversation_title,
        d.network,
        d.body,
        d.status,
        d.created_by,
        d.created_at,
        d.error,
        envelope
    ])?;
    Ok(())
}

fn upsert_entity(tx: &Transaction, entity: &Entity) -> rusqlite::Result<bool> {
    let r = match entity {
        Entity::Account(a) => upsert_account(tx, a),
        Entity::Conversation(c) => upsert_conversation(tx, c),
        Entity::Message(m) => upsert_message(tx, m),
        Entity::Draft(d) => upsert_draft(tx, d),
        Entity::Event(_) => return Ok(false),
    };
    match r {
        Ok(()) => Ok(true),
        // A message whose conversation the replica does not hold (outside the
        // window), or a conversation of an unknown account. Skip it; the next
        // snapshot brings both.
        Err(e) if is_constraint(&e) => {
            tracing::debug!("skipped a {:?} record: {e}", entity.kind());
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

fn stored_seq(tx: &Transaction, kind: EntityKind, id: &str) -> rusqlite::Result<Option<i64>> {
    tx.prepare_cached("SELECT seq FROM mobile_sync_entities WHERE kind = ?1 AND id = ?2")?
        .query_row(params![kind_str(kind), id], |r| r.get(0))
        .optional()
}

fn remember(tx: &Transaction, kind: EntityKind, id: &str, seq: i64, snapshot: Option<i64>) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO mobile_sync_entities (kind, id, seq, snapshot) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(kind, id) DO UPDATE SET seq = excluded.seq, snapshot = excluded.snapshot",
    )?
    .execute(params![kind_str(kind), id, seq, snapshot])?;
    Ok(())
}

fn delete_entity(tx: &Transaction, kind: EntityKind, id: &str) -> rusqlite::Result<()> {
    if let Some(t) = table(kind) {
        tx.execute(&format!("DELETE FROM {t} WHERE id = ?1"), [id])?;
    }
    tx.prepare_cached("DELETE FROM mobile_sync_entities WHERE kind = ?1 AND id = ?2")?.execute(params![kind_str(kind), id])?;
    Ok(())
}

fn message_conversation(tx: &Transaction, id: &str) -> rusqlite::Result<Option<String>> {
    tx.prepare_cached("SELECT conversation_id FROM messages WHERE id = ?1")?.query_row([id], |r| r.get(0)).optional()
}

fn write_cursor(tx: &Transaction, cursor: Option<&Cursor>) -> rusqlite::Result<()> {
    match cursor.and_then(|c| serde_json::to_string(c).ok()) {
        Some(json) => tx.execute(
            "INSERT INTO mobile_sync_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![CURSOR_KEY, json],
        )?,
        None => tx.execute("DELETE FROM mobile_sync_meta WHERE key = ?1", [CURSOR_KEY])?,
    };
    Ok(())
}

/// What a changes batch touched, for the UI.
#[derive(Default)]
struct Touched {
    conversations: BTreeSet<String>,
    messages: BTreeSet<String>,
    drafts: bool,
}

impl Touched {
    fn note(&mut self, kind: EntityKind, id: &str, conversation: Option<String>) {
        match kind {
            EntityKind::Conversation => {
                self.conversations.insert(id.to_string());
                self.messages.insert(id.to_string());
            }
            EntityKind::Message => {
                if let Some(c) = conversation {
                    self.conversations.insert(c.clone());
                    self.messages.insert(c);
                }
            }
            EntityKind::Draft => self.drafts = true,
            EntityKind::Account | EntityKind::Event => {}
        }
    }

    fn changes(self) -> Vec<StoreChange> {
        let mut out = Vec::new();
        if !self.conversations.is_empty() {
            out.push(StoreChange::Conversations { ids: self.conversations.into_iter().collect() });
        }
        out.extend(self.messages.into_iter().map(|conversation_id| StoreChange::Messages { conversation_id }));
        if self.drafts {
            out.push(StoreChange::Drafts);
        }
        out
    }
}

/// The replica as `birdsong-sync`'s phone client sees it.
pub(crate) struct SqlReplica {
    replica: Arc<BirdsongReplica>,
}

impl SqlReplica {
    pub(crate) fn new(replica: Arc<BirdsongReplica>) -> Self {
        Self { replica }
    }
}

fn sync_err(e: MobileError) -> SyncError {
    SyncError::Replica(e.to_string())
}

fn snapshot_key(snapshot: u64) -> i64 {
    i64::try_from(snapshot).unwrap_or(i64::MAX)
}

impl ReplicaStore for SqlReplica {
    fn cursor(&self) -> Option<Cursor> {
        meta(self.replica.store(), CURSOR_KEY).ok().flatten().and_then(|json| serde_json::from_str(&json).ok())
    }

    fn apply_snapshot_part(
        &mut self,
        snapshot: u64,
        first: bool,
        last: bool,
        records: &[Record],
        cursor: &Cursor,
    ) -> Result<(), SyncError> {
        let snap = snapshot_key(snapshot);
        self.replica
            .apply_remote(|store| {
                store.write(|c| {
                    let tx = c.transaction()?;
                    if first {
                        // Until the snapshot completes the old cursor is void.
                        write_cursor(&tx, None)?;
                    }
                    for r in ordered(records) {
                        match r {
                            Record::Upsert { seq, entity } => {
                                if upsert_entity(&tx, entity)? {
                                    remember(&tx, entity.kind(), entity.id(), *seq, Some(snap))?;
                                }
                            }
                            Record::Delete { kind, id, .. } => delete_entity(&tx, *kind, id)?,
                        }
                    }
                    if last {
                        for kind in [EntityKind::Message, EntityKind::Conversation, EntityKind::Draft, EntityKind::Account] {
                            if let Some(t) = table(kind) {
                                tx.execute(
                                    &format!(
                                        "DELETE FROM {t} WHERE id NOT IN
                                           (SELECT id FROM mobile_sync_entities WHERE kind = ?1 AND snapshot = ?2)"
                                    ),
                                    params![kind_str(kind), snap],
                                )?;
                            }
                        }
                        tx.execute("DELETE FROM mobile_sync_entities WHERE snapshot IS NOT ?1", [snap])?;
                        tx.execute("UPDATE mobile_sync_entities SET snapshot = NULL", [])?;
                        write_cursor(&tx, Some(cursor))?;
                    }
                    tx.commit()?;
                    Ok(())
                })?;
                Ok(vec![StoreChange::All])
            })
            .map_err(sync_err)
    }

    fn apply_changes(&mut self, records: &[Record], cursor: &Cursor) -> Result<(), SyncError> {
        self.replica
            .apply_remote(|store| {
                let touched = store.write(|c| {
                    let tx = c.transaction()?;
                    let mut touched = Touched::default();
                    for r in ordered(records) {
                        let (kind, id) = r.key();
                        if stored_seq(&tx, kind, id)?.is_some_and(|s| s > r.seq()) {
                            continue;
                        }
                        match r {
                            Record::Upsert { seq, entity } => {
                                if upsert_entity(&tx, entity)? {
                                    remember(&tx, kind, id, *seq, None)?;
                                    let conv = match entity {
                                        Entity::Message(m) => Some(m.conversation_id.clone()),
                                        _ => None,
                                    };
                                    touched.note(kind, id, conv);
                                }
                            }
                            Record::Delete { .. } => {
                                let conv = if kind == EntityKind::Message { message_conversation(&tx, id)? } else { None };
                                delete_entity(&tx, kind, id)?;
                                touched.note(kind, id, conv);
                            }
                        }
                    }
                    write_cursor(&tx, Some(cursor))?;
                    tx.commit()?;
                    Ok(touched)
                })?;
                Ok(touched.changes())
            })
            .map_err(sync_err)
    }

    fn compact(&mut self, policy: &ReplicaPolicy, now: Millis) -> Result<(), SyncError> {
        let cutoff = policy.cutoff(now);
        let per_conv = i64::from(policy.max_messages_per_conversation);
        let max_convs = i64::from(policy.max_conversations);
        self.replica
            .apply_remote(|store| {
                let removed = store.write(|c| {
                    let tx = c.transaction()?;
                    let mut n = tx.execute("DELETE FROM messages WHERE sent_at < ?1", [cutoff])?;
                    n += tx.execute(
                        "DELETE FROM messages WHERE id IN (
                           SELECT id FROM (
                             SELECT id, ROW_NUMBER() OVER (PARTITION BY conversation_id ORDER BY sent_at DESC, id DESC) AS rn
                             FROM messages)
                           WHERE rn > ?1)",
                        [per_conv],
                    )?;
                    n += tx.execute(
                        "DELETE FROM conversations WHERE id IN (
                           SELECT id FROM conversations ORDER BY last_activity DESC, id DESC LIMIT -1 OFFSET ?1)",
                        [max_convs],
                    )?;
                    tx.execute_batch(
                        "DELETE FROM mobile_sync_entities WHERE kind = 'message' AND id NOT IN (SELECT id FROM messages);
                         DELETE FROM mobile_sync_entities WHERE kind = 'conversation' AND id NOT IN (SELECT id FROM conversations);",
                    )?;
                    tx.commit()?;
                    Ok(n)
                })?;
                Ok(if removed > 0 { vec![StoreChange::All] } else { Vec::new() })
            })
            .map_err(sync_err)
    }

    fn clear(&mut self) -> Result<(), SyncError> {
        self.replica
            .apply_remote(|store| {
                store.write(|c| Ok(wipe(c, true)?))?;
                Ok(vec![StoreChange::All])
            })
            .map_err(sync_err)
    }
}

/// Removes everything synced and every queued command, and tells listeners.
pub(crate) fn wipe_replica(replica: &BirdsongReplica) -> MobileResult<()> {
    replica.apply_remote(|store| {
        store.write(|c| Ok(wipe(c, true)?))?;
        Ok(vec![StoreChange::All])
    })
}
