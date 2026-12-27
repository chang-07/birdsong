//! A change feed over the store, for replication to other devices (`birdsong-sync`).
//!
//! When the change log is on, SQLite triggers record every insert, update and
//! delete of accounts, conversations, messages and outbox drafts in `change_log`.
//! The log keeps one row per entity: a new change of the same entity replaces its
//! row with a higher `seq`. A reader that has seen everything up to `seq = n`
//! asks for [`Store::changes_since`]`(n)` and loads the current state of each
//! entity named there (or treats it as gone when the row says `deleted`).
//!
//! The triggers live in the database file, so writes from every process (the
//! app, the CLI, `birdsong mcp`) are logged. They exist only while the log is
//! on: a Mac with no paired phone pays nothing.
//!
//! Cursors are only meaningful within one `epoch`. The epoch changes each time
//! the log is turned on, so a reader with a cursor of another epoch, or below
//! `floor` (rows up to `floor` were compacted away), must start again from a
//! full snapshot.

use rusqlite::{Connection, OptionalExtension, params};

use crate::model::{Conversation, Message, Millis};
use crate::store::{Result, Store, conversation_row, message_row};

/// The `sync_state` account id that holds the log's epoch and floor.
const STATE: &str = "_changes";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    Account,
    Conversation,
    Message,
    Outbox,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Conversation => "conversation",
            Self::Message => "message",
            Self::Outbox => "outbox",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "account" => Some(Self::Account),
            "conversation" => Some(Self::Conversation),
            "message" => Some(Self::Message),
            "outbox" => Some(Self::Outbox),
            _ => None,
        }
    }
}

/// One entry of the change log: the newest change of one entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub seq: i64,
    pub kind: ChangeKind,
    pub entity_id: String,
    pub deleted: bool,
}

/// Where the change log stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeLogState {
    /// Changes when the log is turned on. Cursors of another epoch are void.
    pub epoch: String,
    /// Every change with `seq <= floor` was compacted away. A reader whose cursor is
    /// below the floor missed some of them and needs a full snapshot.
    pub floor: i64,
    /// The highest `seq` handed out so far (0 when none).
    pub latest: i64,
}

/// One trigger set per table: (table, kind, the id column, extra statements that
/// also mark the parent conversation of a message).
const TRIGGERS: &[(&str, &str, &str, bool)] = &[
    ("accounts", "account", "id", false),
    ("conversations", "conversation", "id", false),
    ("messages", "message", "id", true),
    ("outbox", "outbox", "id", false),
];

fn log_stmt(kind: &str, id: &str, deleted: u8) -> String {
    // DELETE then INSERT, not INSERT OR REPLACE: an outer `INSERT OR IGNORE` would
    // turn the trigger's conflict clause into IGNORE and keep the stale row.
    format!(
        "DELETE FROM change_log WHERE kind = '{kind}' AND entity_id = {id};
         INSERT INTO change_log (kind, entity_id, deleted) VALUES ('{kind}', {id}, {deleted});"
    )
}

fn trigger_sql() -> String {
    let mut sql = String::new();
    for (table, kind, col, parent) in TRIGGERS {
        for (suffix, event, row, deleted) in
            [("ai", "INSERT", "new", 0u8), ("au", "UPDATE", "new", 0u8), ("ad", "DELETE", "old", 1u8)]
        {
            let mut body = log_stmt(kind, &format!("{row}.{col}"), deleted);
            if *parent {
                body.push_str(&log_stmt("conversation", &format!("{row}.conversation_id"), 0));
            }
            sql.push_str(&format!(
                "CREATE TRIGGER IF NOT EXISTS change_{table}_{suffix} AFTER {event} ON {table} BEGIN {body} END;\n"
            ));
        }
    }
    sql
}

fn drop_trigger_sql() -> String {
    TRIGGERS
        .iter()
        .flat_map(|(table, ..)| ["ai", "au", "ad"].map(|s| format!("DROP TRIGGER IF EXISTS change_{table}_{s};\n")))
        .collect()
}

fn latest_seq(c: &Connection) -> Result<i64> {
    Ok(c.query_row("SELECT seq FROM sqlite_sequence WHERE name = 'change_log'", [], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

fn state_value(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(c.prepare_cached("SELECT value FROM sync_state WHERE account_id = ?1 AND key = ?2")?
        .query_row(params![STATE, key], |r| r.get(0))
        .optional()?)
}

fn set_state_value(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.prepare_cached(
        "INSERT INTO sync_state (account_id, key, value) VALUES (?1, ?2, ?3)
         ON CONFLICT(account_id, key) DO UPDATE SET value = excluded.value",
    )?
    .execute(params![STATE, key, value])?;
    Ok(())
}

impl Store {
    /// Turns the change log on (idempotent) and returns its state. The first call,
    /// and the first after [`Store::disable_change_log`], starts a new epoch.
    pub fn enable_change_log(&self) -> Result<ChangeLogState> {
        self.write(|c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let on = state_value(&tx, "epoch")?.is_some() && Self::triggers_present(&tx)?;
            if !on {
                tx.execute_batch(&trigger_sql())?;
                let latest = latest_seq(&tx)?;
                tx.execute("DELETE FROM change_log", [])?;
                set_state_value(&tx, "epoch", &uuid::Uuid::new_v4().simple().to_string())?;
                set_state_value(&tx, "floor", &latest.to_string())?;
            }
            tx.commit()?;
            Ok(())
        })?;
        self.change_log_state()?.ok_or_else(|| crate::StoreError::Other("change log did not start".into()))
    }

    /// Turns the change log off and empties it. Cursors handed out so far become void.
    pub fn disable_change_log(&self) -> Result<()> {
        self.write(|c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute_batch(&drop_trigger_sql())?;
            tx.execute("DELETE FROM change_log", [])?;
            tx.execute("DELETE FROM sync_state WHERE account_id = ?1", [STATE])?;
            tx.commit()?;
            Ok(())
        })
    }

    fn triggers_present(c: &Connection) -> Result<bool> {
        let n: i64 = c.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'change\\_%' ESCAPE '\\'",
            [],
            |r| r.get(0),
        )?;
        Ok(n == i64::try_from(TRIGGERS.len().saturating_mul(3)).unwrap_or(i64::MAX))
    }

    /// The log's epoch, floor and latest seq, or `None` while it is off.
    pub fn change_log_state(&self) -> Result<Option<ChangeLogState>> {
        self.write(|c| {
            let Some(epoch) = state_value(c, "epoch")? else { return Ok(None) };
            if !Self::triggers_present(c)? {
                return Ok(None);
            }
            let floor = state_value(c, "floor")?.and_then(|v| v.parse().ok()).unwrap_or(0);
            Ok(Some(ChangeLogState { epoch, floor, latest: latest_seq(c)? }))
        })
    }

    /// Up to `limit` changes with `seq > after`, oldest first.
    pub fn changes_since(&self, after: i64, limit: usize) -> Result<Vec<Change>> {
        let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        self.write(|c| {
            let mut s = c.prepare_cached(
                "SELECT seq, kind, entity_id, deleted FROM change_log WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            )?;
            let rows = s.query_map(params![after, limit], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)? != 0))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (seq, kind, entity_id, deleted) = row?;
                if let Some(kind) = ChangeKind::parse(&kind) {
                    out.push(Change { seq, kind, entity_id, deleted });
                }
            }
            Ok(out)
        })
    }

    /// Drops every change with `seq <= through` and raises the floor to it. Call it
    /// with the lowest cursor every reader has confirmed. Returns the rows dropped.
    pub fn compact_change_log(&self, through: i64) -> Result<usize> {
        self.write(|c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let floor: i64 = state_value(&tx, "floor")?.and_then(|v| v.parse().ok()).unwrap_or(0);
            let through = through.min(latest_seq(&tx)?);
            if through <= floor {
                return Ok(0);
            }
            let n = tx.execute("DELETE FROM change_log WHERE seq <= ?1", [through])?;
            set_state_value(&tx, "floor", &through.to_string())?;
            tx.commit()?;
            Ok(n)
        })
    }

    /// Ids of conversations with activity at or after `since`, newest first,
    /// archived ones included.
    pub fn recent_conversation_ids(&self, since: Millis, limit: usize) -> Result<Vec<String>> {
        let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        self.read(|c| {
            let mut s = c.prepare_cached(
                "SELECT id FROM conversations WHERE last_activity >= ?1 ORDER BY last_activity DESC, id LIMIT ?2",
            )?;
            let rows = s.query_map(params![since, limit], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The newest `limit` messages of a conversation sent at or after `since`,
    /// oldest first, without HTML.
    pub fn messages_since(&self, conversation_id: &str, since: Millis, limit: usize) -> Result<Vec<Message>> {
        let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        self.read(|c| {
            let mut s = c.prepare_cached(
                "SELECT * FROM (SELECT m.rowid AS rid, m.* FROM messages m
                   WHERE conversation_id = ?1 AND sent_at >= ?2 ORDER BY sent_at DESC, m.rowid DESC LIMIT ?3)
                 ORDER BY sent_at ASC, rid ASC",
            )?;
            let rows = s.query_map(params![conversation_id, since, limit], message_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Conversation metadata (with its unread count) for many ids at once; unknown ids are skipped.
    pub fn conversations_by_ids(&self, ids: &[String]) -> Result<Vec<Conversation>> {
        self.read(|c| {
            let mut s = c.prepare_cached(
                "SELECT c.*, (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0)
                   AS unread_count FROM conversations c WHERE c.id = ?1",
            )?;
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(conv) = s.query_row([id], conversation_row).optional()? {
                    out.push(conv);
                }
            }
            Ok(out)
        })
    }
}
