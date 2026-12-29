//! The relay's SQLite store: devices (public keys), grants, pairing slots and
//! mailboxes of sealed frames. Nothing here can be decrypted by the relay.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use birdsong_sync::DeviceId;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS devices (
  id         BLOB PRIMARY KEY,
  public_key BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  last_seen  INTEGER NOT NULL,
  push_token TEXT
);
-- Unordered device pairs allowed to exchange frames; a < b.
CREATE TABLE IF NOT EXISTS grants (
  a          BLOB NOT NULL,
  b          BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (a, b)
);
CREATE TABLE IF NOT EXISTS slots (
  token_hash BLOB PRIMARY KEY,
  owner      BLOB NOT NULL,
  expires_at INTEGER NOT NULL,
  uses       INTEGER NOT NULL DEFAULT 0
);
-- A device that posted a pair request to a slot; the slot owner may then grant it.
CREATE TABLE IF NOT EXISTS pair_posts (
  owner      BLOB NOT NULL,
  sender     BLOB NOT NULL,
  expires_at INTEGER NOT NULL,
  PRIMARY KEY (owner, sender)
);
CREATE TABLE IF NOT EXISTS mailbox (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  recipient  BLOB NOT NULL,
  sender     BLOB NOT NULL,
  frame      BLOB NOT NULL,
  size       INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mailbox_recipient ON mailbox(recipient, id);
CREATE INDEX IF NOT EXISTS idx_mailbox_expiry ON mailbox(expires_at);
";

/// How many slots one device may have open at once.
const MAX_SLOTS_PER_OWNER: i64 = 8;
/// How many pair requests one slot accepts.
const MAX_SLOT_USES: i64 = 5;
/// The longest a slot stays open, whatever the hub asks for.
const MAX_SLOT_SECS: i64 = 3600;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database: {0}")]
    Sql(#[from] rusqlite::Error),
    /// The recipient's mailbox is full.
    #[error("mailbox full")]
    Quota,
    /// All mailboxes together reached the store limit.
    #[error("relay storage full")]
    StoreFull,
    /// The device id is registered with another key.
    #[error("device id registered with another key")]
    KeyMismatch,
    #[error("too many open pairing slots")]
    TooManySlots,
}

pub type Result<T> = std::result::Result<T, DbError>;

fn pair(a: &DeviceId, b: &DeviceId) -> ([u8; 16], [u8; 16]) {
    if a.0 <= b.0 { (a.0, b.0) } else { (b.0, a.0) }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepStats {
    pub frames: usize,
    pub slots: usize,
    pub devices: usize,
}

pub struct Db {
    conn: Mutex<Connection>,
    /// Frames and bytes in all mailboxes, kept in step with every insert and delete.
    total_frames: AtomicU64,
    total_bytes: AtomicU64,
}

fn to_u64(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// Runs a `DELETE ... RETURNING size` statement and returns (rows, bytes).
fn delete_sized(c: &Connection, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<(u64, u64)> {
    let mut s = c.prepare_cached(sql)?;
    let mut rows = s.query(params)?;
    let (mut n, mut bytes) = (0u64, 0u64);
    while let Some(r) = rows.next()? {
        n = n.saturating_add(1);
        bytes = bytes.saturating_add(to_u64(r.get::<_, i64>(0)?));
    }
    Ok((n, bytes))
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = if path.as_os_str() == ":memory:" { Connection::open_in_memory()? } else { Connection::open(path)? };
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        let (frames, bytes): (i64, i64) =
            conn.query_row("SELECT COUNT(*), COALESCE(SUM(size), 0) FROM mailbox", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(Self {
            conn: Mutex::new(conn),
            total_frames: AtomicU64::new(to_u64(frames)),
            total_bytes: AtomicU64::new(to_u64(bytes)),
        })
    }

    /// Frames and bytes waiting in all mailboxes.
    pub fn totals(&self) -> (u64, u64) {
        (self.total_frames.load(Ordering::Relaxed), self.total_bytes.load(Ordering::Relaxed))
    }

    fn removed(&self, (frames, bytes): (u64, u64)) {
        // Callers hold the connection lock, so no other update races this one.
        let sub = |a: &AtomicU64, n: u64| a.store(a.load(Ordering::Relaxed).saturating_sub(n), Ordering::Relaxed);
        sub(&self.total_frames, frames);
        sub(&self.total_bytes, bytes);
    }

    /// Registered devices.
    pub fn device_count(&self) -> Result<u64> {
        let n: i64 = self.conn.lock().query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))?;
        Ok(to_u64(n))
    }

    /// Whether `id` has logged in before.
    pub fn is_known(&self, id: &DeviceId) -> Result<bool> {
        Ok(self.conn.lock().query_row("SELECT EXISTS (SELECT 1 FROM devices WHERE id = ?1)", [&id.0[..]], |r| r.get(0))?)
    }

    /// Registers a device on first login, or checks its key on later ones.
    pub fn login(&self, id: &DeviceId, public_key: &[u8; 32], now: i64) -> Result<()> {
        let c = self.conn.lock();
        let known: Option<Vec<u8>> =
            c.query_row("SELECT public_key FROM devices WHERE id = ?1", [&id.0[..]], |r| r.get(0)).optional()?;
        match known {
            Some(k) if k.as_slice() != public_key => Err(DbError::KeyMismatch),
            Some(_) => {
                c.execute("UPDATE devices SET last_seen = ?2 WHERE id = ?1", params![&id.0[..], now])?;
                Ok(())
            }
            None => {
                c.execute(
                    "INSERT INTO devices (id, public_key, created_at, last_seen) VALUES (?1, ?2, ?3, ?3)",
                    params![&id.0[..], &public_key[..], now],
                )?;
                Ok(())
            }
        }
    }

    pub fn set_push_token(&self, id: &DeviceId, token: Option<&str>) -> Result<()> {
        self.conn.lock().execute("UPDATE devices SET push_token = ?2 WHERE id = ?1", params![&id.0[..], token])?;
        Ok(())
    }

    pub fn push_token(&self, id: &DeviceId) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .query_row("SELECT push_token FROM devices WHERE id = ?1", [&id.0[..]], |r| r.get(0))
            .optional()?
            .flatten())
    }

    /// Clears `id`'s push token if it is still `token` (APNs said it is no longer valid).
    pub fn drop_push_token(&self, id: &DeviceId, token: &str) -> Result<bool> {
        let n = self
            .conn
            .lock()
            .execute("UPDATE devices SET push_token = NULL WHERE id = ?1 AND push_token = ?2", params![&id.0[..], token])?;
        Ok(n > 0)
    }

    pub fn authorized(&self, a: &DeviceId, b: &DeviceId) -> Result<bool> {
        let (x, y) = pair(a, b);
        Ok(self.conn.lock().query_row(
            "SELECT EXISTS (SELECT 1 FROM grants WHERE a = ?1 AND b = ?2)",
            params![&x[..], &y[..]],
            |r| r.get(0),
        )?)
    }

    /// `owner` allows `peer`. Only possible when the link already exists or `peer`
    /// recently posted a pair request to one of `owner`'s slots, so a device cannot
    /// attach itself to someone else's mailbox.
    pub fn grant(&self, owner: &DeviceId, peer: &DeviceId, now: i64) -> Result<bool> {
        if self.authorized(owner, peer)? {
            return Ok(true);
        }
        let c = self.conn.lock();
        let posted: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM pair_posts WHERE owner = ?1 AND sender = ?2 AND expires_at >= ?3)",
            params![&owner.0[..], &peer.0[..], now],
            |r| r.get(0),
        )?;
        if !posted {
            return Ok(false);
        }
        let (x, y) = pair(owner, peer);
        c.execute("INSERT OR IGNORE INTO grants (a, b, created_at) VALUES (?1, ?2, ?3)", params![&x[..], &y[..], now])?;
        c.execute("DELETE FROM pair_posts WHERE owner = ?1 AND sender = ?2", params![&owner.0[..], &peer.0[..]])?;
        Ok(true)
    }

    /// Removes the link and deletes frames waiting for `me` from `peer`.
    pub fn revoke(&self, me: &DeviceId, peer: &DeviceId) -> Result<()> {
        let (x, y) = pair(me, peer);
        let c = self.conn.lock();
        c.execute("DELETE FROM grants WHERE a = ?1 AND b = ?2", params![&x[..], &y[..]])?;
        let gone = delete_sized(
            &c,
            "DELETE FROM mailbox WHERE recipient = ?1 AND sender = ?2 RETURNING size",
            params![&me.0[..], &peer.0[..]],
        )?;
        self.removed(gone);
        Ok(())
    }

    pub fn open_slot(&self, owner: &DeviceId, token_hash: &[u8; 32], expires_at: i64, now: i64) -> Result<()> {
        let c = self.conn.lock();
        let open: i64 = c.query_row(
            "SELECT COUNT(*) FROM slots WHERE owner = ?1 AND expires_at >= ?2",
            params![&owner.0[..], now],
            |r| r.get(0),
        )?;
        if open >= MAX_SLOTS_PER_OWNER {
            return Err(DbError::TooManySlots);
        }
        let expires_at = expires_at.min(now.saturating_add(MAX_SLOT_SECS));
        c.execute(
            "INSERT OR REPLACE INTO slots (token_hash, owner, expires_at, uses) VALUES (?1, ?2, ?3, 0)",
            params![&token_hash[..], &owner.0[..], expires_at],
        )?;
        Ok(())
    }

    /// Spends one use of a slot by `sender`. Returns the slot's owner.
    pub fn use_slot(&self, token_hash: &[u8; 32], sender: &DeviceId, now: i64) -> Result<Option<DeviceId>> {
        let c = self.conn.lock();
        let row: Option<(Vec<u8>, i64)> = c
            .query_row(
                "SELECT owner, expires_at FROM slots WHERE token_hash = ?1 AND uses < ?2 AND expires_at >= ?3",
                params![&token_hash[..], MAX_SLOT_USES, now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((owner, expires_at)) = row else { return Ok(None) };
        let Ok(owner) = <[u8; 16]>::try_from(owner.as_slice()) else { return Ok(None) };
        c.execute("UPDATE slots SET uses = uses + 1 WHERE token_hash = ?1", [&token_hash[..]])?;
        c.execute(
            "INSERT OR REPLACE INTO pair_posts (owner, sender, expires_at) VALUES (?1, ?2, ?3)",
            params![&owner[..], &sender.0[..], expires_at],
        )?;
        Ok(Some(DeviceId(owner)))
    }

    /// Stores a frame for `recipient`. Returns its delivery id.
    pub fn enqueue(
        &self,
        recipient: &DeviceId,
        sender: &DeviceId,
        frame: &[u8],
        expires_at: i64,
        max_bytes: u64,
        max_frames: u64,
    ) -> Result<u64> {
        self.enqueue_capped(recipient, sender, frame, expires_at, max_bytes, max_frames, u64::MAX)
    }

    /// [`Db::enqueue`] that also refuses the frame when all mailboxes together would
    /// pass `store_max_bytes`.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_capped(
        &self,
        recipient: &DeviceId,
        sender: &DeviceId,
        frame: &[u8],
        expires_at: i64,
        max_bytes: u64,
        max_frames: u64,
        store_max_bytes: u64,
    ) -> Result<u64> {
        let len = u64::try_from(frame.len()).unwrap_or(u64::MAX);
        if self.total_bytes.load(Ordering::Relaxed).saturating_add(len) > store_max_bytes {
            return Err(DbError::StoreFull);
        }
        let c = self.conn.lock();
        let (count, bytes): (i64, i64) = c.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM mailbox WHERE recipient = ?1",
            [&recipient.0[..]],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let size = i64::try_from(frame.len()).unwrap_or(i64::MAX);
        let over_frames = u64::try_from(count).unwrap_or(u64::MAX) >= max_frames;
        let over_bytes = u64::try_from(bytes.saturating_add(size)).unwrap_or(u64::MAX) > max_bytes;
        if over_frames || over_bytes {
            return Err(DbError::Quota);
        }
        c.execute(
            "INSERT INTO mailbox (recipient, sender, frame, size, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![&recipient.0[..], &sender.0[..], frame, size, expires_at],
        )?;
        self.total_frames.fetch_add(1, Ordering::Relaxed);
        self.total_bytes.fetch_add(len, Ordering::Relaxed);
        Ok(u64::try_from(c.last_insert_rowid()).unwrap_or(0))
    }

    /// Frames for `recipient` with delivery id above `after`, oldest first.
    pub fn fetch(&self, recipient: &DeviceId, after: u64, limit: usize, now: i64) -> Result<Vec<(u64, Vec<u8>)>> {
        let c = self.conn.lock();
        let mut s = c.prepare_cached(
            "SELECT id, frame FROM mailbox WHERE recipient = ?1 AND id > ?2 AND expires_at >= ?3 ORDER BY id LIMIT ?4",
        )?;
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(64);
        let rows = s.query_map(params![&recipient.0[..], after, now, limit], |r| {
            Ok((u64::try_from(r.get::<_, i64>(0)?).unwrap_or(0), r.get::<_, Vec<u8>>(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn queued(&self, recipient: &DeviceId) -> Result<u64> {
        let n: i64 =
            self.conn.lock().query_row("SELECT COUNT(*) FROM mailbox WHERE recipient = ?1", [&recipient.0[..]], |r| r.get(0))?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// Deletes delivered frames. Only the recipient can ack its own frames.
    pub fn ack(&self, recipient: &DeviceId, ids: &[u64]) -> Result<()> {
        let c = self.conn.lock();
        // One commit for the whole batch instead of one per id.
        let tx = c.unchecked_transaction()?;
        let mut gone = (0u64, 0u64);
        for id in ids {
            let (n, b) = delete_sized(
                &c,
                "DELETE FROM mailbox WHERE recipient = ?1 AND id = ?2 RETURNING size",
                params![&recipient.0[..], i64::try_from(*id).unwrap_or(-1)],
            )?;
            gone = (gone.0.saturating_add(n), gone.1.saturating_add(b));
        }
        tx.commit()?;
        self.removed(gone);
        Ok(())
    }

    /// Deletes expired frames, slots and pair posts, and idle devices that have no
    /// grants and no frames.
    pub fn sweep(&self, now: i64, idle_before: i64) -> Result<SweepStats> {
        let c = self.conn.lock();
        let gone = delete_sized(&c, "DELETE FROM mailbox WHERE expires_at < ?1 RETURNING size", [now])?;
        self.removed(gone);
        let frames = usize::try_from(gone.0).unwrap_or(usize::MAX);
        let slots = c.execute("DELETE FROM slots WHERE expires_at < ?1", [now])?;
        c.execute("DELETE FROM pair_posts WHERE expires_at < ?1", [now])?;
        let devices = c.execute(
            "DELETE FROM devices WHERE last_seen < ?1
               AND NOT EXISTS (SELECT 1 FROM grants WHERE a = devices.id OR b = devices.id)
               AND NOT EXISTS (SELECT 1 FROM mailbox WHERE recipient = devices.id)",
            [idle_before],
        )?;
        Ok(SweepStats { frames, slots, devices })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use ::core::prelude::v1::test;

    fn id(b: u8) -> DeviceId {
        DeviceId([b; 16])
    }

    #[test]
    fn login_pins_the_key() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.login(&id(1), &[1; 32], 0).unwrap();
        db.login(&id(1), &[1; 32], 5).unwrap();
        assert!(matches!(db.login(&id(1), &[2; 32], 6), Err(DbError::KeyMismatch)));
    }

    #[test]
    fn grants_need_a_pair_post() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let (hub, phone) = (id(1), id(2));
        assert!(!db.grant(&phone, &hub, 0).unwrap(), "a device cannot attach itself");
        db.open_slot(&hub, &[9; 32], 100, 0).unwrap();
        assert_eq!(db.use_slot(&[9; 32], &phone, 10).unwrap(), Some(hub));
        assert!(db.grant(&hub, &phone, 10).unwrap());
        assert!(db.authorized(&phone, &hub).unwrap());
        db.revoke(&phone, &hub).unwrap();
        assert!(!db.authorized(&hub, &phone).unwrap());
        // Slots expire and run out of uses.
        assert_eq!(db.use_slot(&[9; 32], &phone, 101).unwrap(), None);
        db.open_slot(&hub, &[8; 32], 100, 0).unwrap();
        for _ in 0..MAX_SLOT_USES {
            assert!(db.use_slot(&[8; 32], &phone, 1).unwrap().is_some());
        }
        assert!(db.use_slot(&[8; 32], &phone, 1).unwrap().is_none());
    }

    #[test]
    fn mailbox_quota_fetch_ack_and_sweep() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let (a, b) = (id(1), id(2));
        let i1 = db.enqueue(&a, &b, &[0; 10], 100, 25, 10).unwrap();
        let i2 = db.enqueue(&a, &b, &[0; 10], 50, 25, 10).unwrap();
        assert!(matches!(db.enqueue(&a, &b, &[0; 10], 100, 25, 10), Err(DbError::Quota)));
        assert_eq!(db.fetch(&a, 0, 10, 0).unwrap().len(), 2);
        assert_eq!(db.fetch(&a, i1, 10, 0).unwrap().len(), 1);
        // Someone else cannot ack a's frames.
        db.ack(&b, &[i1]).unwrap();
        assert_eq!(db.queued(&a).unwrap(), 2);
        db.ack(&a, &[i1]).unwrap();
        assert_eq!(db.queued(&a).unwrap(), 1);
        assert_eq!(db.totals(), (1, 10));
        let s = db.sweep(60, 0).unwrap();
        assert_eq!(s.frames, 1);
        assert_eq!(db.totals(), (0, 0));
        assert!(db.fetch(&a, 0, 10, 0).unwrap().iter().all(|(id, _)| *id != i2));
    }

    #[test]
    fn store_cap_and_totals_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.sqlite");
        let db = Db::open(&path).unwrap();
        let (a, b) = (id(1), id(2));
        db.enqueue_capped(&a, &b, &[0; 10], 100, 1000, 100, 25).unwrap();
        db.enqueue_capped(&a, &b, &[0; 10], 100, 1000, 100, 25).unwrap();
        assert!(matches!(db.enqueue_capped(&a, &b, &[0; 10], 100, 1000, 100, 25), Err(DbError::StoreFull)));
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(db.totals(), (2, 20));
        db.revoke(&a, &b).unwrap();
        assert_eq!(db.totals(), (0, 0));
    }

    #[test]
    fn push_token_is_dropped_only_if_unchanged() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.login(&id(1), &[1; 32], 0).unwrap();
        db.set_push_token(&id(1), Some("new")).unwrap();
        assert!(!db.drop_push_token(&id(1), "old").unwrap());
        assert_eq!(db.push_token(&id(1)).unwrap().as_deref(), Some("new"));
        assert!(db.drop_push_token(&id(1), "new").unwrap());
        assert_eq!(db.push_token(&id(1)).unwrap(), None);
    }

    #[test]
    fn idle_devices_are_forgotten() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.login(&id(1), &[1; 32], 0).unwrap();
        db.login(&id(2), &[2; 32], 0).unwrap();
        db.enqueue(&id(2), &id(1), &[1], 1_000, 100, 10).unwrap();
        let s = db.sweep(10, 5).unwrap();
        assert_eq!(s.devices, 1, "device 2 still has a frame waiting");
    }
}
