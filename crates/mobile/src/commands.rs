//! The phone's command queue: a table in the replica database that holds the
//! changes the phone asks the Mac to make, in order, until the sync layer
//! delivers them.

use birdsong_core::{Store, now_millis};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::types::{CommandStatus, MobileError, MobileResult, OutboxCommand, QueuedCommand};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mobile_commands (
  seq          INTEGER PRIMARY KEY AUTOINCREMENT,
  id           TEXT NOT NULL UNIQUE,
  kind         TEXT NOT NULL,
  target_id    TEXT NOT NULL,
  payload      TEXT NOT NULL,
  status       TEXT NOT NULL DEFAULT 'queued',
  created_at   INTEGER NOT NULL,
  delivered_at INTEGER,
  error        TEXT
);
CREATE INDEX IF NOT EXISTS idx_mobile_commands_status ON mobile_commands(status, seq);
CREATE INDEX IF NOT EXISTS idx_mobile_commands_target ON mobile_commands(target_id, status);
";

const COLUMNS: &str = "seq, id, payload, status, created_at, error";

fn row(r: &Row) -> rusqlite::Result<(QueuedCommandRow, String)> {
    Ok((
        QueuedCommandRow {
            seq: r.get(0)?,
            id: r.get(1)?,
            status: CommandStatus::parse(&r.get::<_, String>(3)?),
            created_at: r.get(4)?,
            error: r.get(5)?,
        },
        r.get(2)?,
    ))
}

struct QueuedCommandRow {
    seq: i64,
    id: String,
    status: CommandStatus,
    created_at: i64,
    error: Option<String>,
}

fn decode(rows: Vec<(QueuedCommandRow, String)>) -> Vec<QueuedCommand> {
    rows.into_iter()
        .filter_map(|(r, payload)| match serde_json::from_str::<OutboxCommand>(&payload) {
            Ok(command) => Some(QueuedCommand {
                id: r.id,
                seq: r.seq,
                command,
                status: r.status,
                created_at: r.created_at,
                error: r.error,
            }),
            Err(e) => {
                // A row from a newer build this one cannot read. Skip it rather
                // than fail the whole list.
                tracing::warn!("skipping unreadable command {}: {e}", r.id);
                None
            }
        })
        .collect()
}

pub(crate) fn install(store: &Store) -> MobileResult<()> {
    store.write(|c| {
        c.execute_batch(SCHEMA)?;
        // `attempt` counts retries of a failed command. The Mac remembers results by
        // command id, so each retry goes out under a new wire id (see `wire_id`).
        let has_attempt: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('mobile_commands') WHERE name = 'attempt')",
            [],
            |r| r.get(0),
        )?;
        if !has_attempt {
            c.execute_batch("ALTER TABLE mobile_commands ADD COLUMN attempt INTEGER NOT NULL DEFAULT 0")?;
        }
        Ok(())
    })?;
    Ok(())
}

/// The id a command carries to the Mac: the queue id, plus `#<attempt>` after a retry.
pub(crate) fn wire_id(id: &str, attempt: i64) -> String {
    if attempt == 0 { id.to_string() } else { format!("{id}#{attempt}") }
}

/// The queue id inside a wire id.
pub(crate) fn queue_id(wire_id: &str) -> &str {
    wire_id.split_once('#').map_or(wire_id, |(id, _)| id)
}

/// Queued commands with their attempt number, oldest first, for the sync engine.
pub(crate) fn queued_for_wire(store: &Store, limit: u32) -> MobileResult<Vec<(QueuedCommand, i64)>> {
    let commands = queued(store, limit)?;
    let attempts: std::collections::HashMap<String, i64> = store.read(|c| {
        let mut s = c.prepare_cached("SELECT id, attempt FROM mobile_commands WHERE status = 'queued'")?;
        Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
    })?;
    Ok(commands
        .into_iter()
        .map(|q| {
            let attempt = attempts.get(&q.id).copied().unwrap_or(0);
            (q, attempt)
        })
        .collect())
}

/// Moves a failed command back to queued with the next attempt number.
pub(crate) fn requeue_failed(store: &Store, id: &str) -> MobileResult<bool> {
    let n = store.write(|c| {
        Ok(c.execute(
            "UPDATE mobile_commands SET status = 'queued', error = NULL, attempt = attempt + 1
             WHERE id = ?1 AND status = 'failed'",
            [id],
        )?)
    })?;
    Ok(n == 1)
}


pub(crate) fn insert(store: &Store, command: &OutboxCommand) -> MobileResult<String> {
    let id = uuid::Uuid::new_v4().to_string().to_uppercase();
    let payload = serde_json::to_string(command)?;
    store.write(|c| {
        c.execute(
            "INSERT INTO mobile_commands (id, kind, target_id, payload, status, created_at)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5)",
            params![id, command.kind(), command.target(), payload, now_millis()],
        )?;
        Ok(())
    })?;
    Ok(id)
}

fn select(c: &Connection, where_clause: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<QueuedCommand>> {
    let sql = format!("SELECT {COLUMNS} FROM mobile_commands WHERE {where_clause}");
    let mut s = c.prepare_cached(&sql)?;
    let rows = s.query_map(p, row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(decode(rows))
}

/// Commands not yet delivered (queued or failed), oldest first; only those
/// for `target` when it is set.
pub(crate) fn undelivered(store: &Store, target: Option<&str>) -> MobileResult<Vec<QueuedCommand>> {
    Ok(store.read(|c| {
        Ok(match target {
            Some(t) => select(c, "status != 'delivered' AND target_id = ?1 ORDER BY seq", [t])?,
            None => select(c, "status != 'delivered' ORDER BY seq", [])?,
        })
    })?)
}

/// Queued commands for the sync layer, oldest first.
pub(crate) fn queued(store: &Store, limit: u32) -> MobileResult<Vec<QueuedCommand>> {
    Ok(store.read(|c| Ok(select(c, "status = 'queued' ORDER BY seq LIMIT ?1", [i64::from(limit.max(1))])?))?)
}

/// Ids of drafts that already have an approve or discard on its way.
pub(crate) fn drafts_in_flight(store: &Store) -> MobileResult<Vec<String>> {
    Ok(store.read(|c| {
        let mut s = c.prepare_cached(
            "SELECT DISTINCT target_id FROM mobile_commands
             WHERE kind IN ('approve_draft', 'discard_draft') AND status != 'failed'",
        )?;
        Ok(s.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?)
    })?)
}

pub(crate) fn get(store: &Store, id: &str) -> MobileResult<Option<QueuedCommand>> {
    Ok(store.read(|c| {
        let found = c
            .prepare_cached(&format!("SELECT {COLUMNS} FROM mobile_commands WHERE id = ?1"))?
            .query_row([id], row)
            .optional()?;
        Ok(decode(found.into_iter().collect()).pop())
    })?)
}

/// Moves `id` to `to` only if it is now `from`. Returns whether it moved.
pub(crate) fn transition(
    store: &Store,
    id: &str,
    from: &[CommandStatus],
    to: CommandStatus,
    error: Option<&str>,
) -> MobileResult<bool> {
    let current = get(store, id)?.ok_or_else(|| MobileError::NotFound { id: id.into() })?;
    if !from.contains(&current.status) {
        return Ok(false);
    }
    let delivered_at = (to == CommandStatus::Delivered).then(now_millis);
    let changed = store.write(|c| {
        Ok(c.execute(
            "UPDATE mobile_commands SET status = ?1, error = ?2, delivered_at = ?3 WHERE id = ?4 AND status = ?5",
            params![to.as_str(), error, delivered_at, id, current.status.as_str()],
        )?)
    })?;
    Ok(changed == 1)
}

pub(crate) fn delete_failed(store: &Store, id: &str) -> MobileResult<bool> {
    let n = store.write(|c| Ok(c.execute("DELETE FROM mobile_commands WHERE id = ?1 AND status = 'failed'", [id])?))?;
    Ok(n == 1)
}

pub(crate) fn prune_delivered(store: &Store, older_than: i64) -> MobileResult<usize> {
    Ok(store.write(|c| {
        Ok(c.execute("DELETE FROM mobile_commands WHERE status = 'delivered' AND delivered_at < ?1", [older_than])?)
    })?)
}
