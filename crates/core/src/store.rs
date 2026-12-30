use std::path::Path;

use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params, params_from_iter, types::Value};
use sha1::{Digest, Sha1};

use crate::model::*;

pub type Result<T> = std::result::Result<T, StoreError>;

/// Every `messages` column `message_row` reads, for a table aliased `m`. HTML lives in
/// `message_html` and is loaded only where it is shown.
macro_rules! message_columns {
    () => {
        "m.id, m.conversation_id, m.account_id, m.external_id, m.sender_name, m.sender_handle, m.sent_at,
         m.subject, m.body, m.outbound, m.read, m.attachments, m.reactions, m.delivered_at, m.read_at"
    };
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
    /// The database file is corrupt or is not a database. Nothing is deleted:
    /// the message tells the user what to do with the file.
    #[error(
        "The Birdsong database is damaged: {0}. Quit Birdsong and restore {1} from a backup, \
         or move it aside to start with an empty database. Birdsong did not delete anything."
    )]
    Damaged(String, String),
}

/// Rows deleted per transaction when an account is purged. Each chunk commits and
/// releases the writer, so the CLI and MCP server wait at most one chunk.
const PURGE_CHUNK: i64 = 2_000;
/// The pause between purge chunks, long enough for a waiting connection's busy
/// handler to take the lock.
const PURGE_PAUSE: std::time::Duration = std::time::Duration::from_millis(30);
/// How far ahead of now a message may be dated. A later date is clamped, so a
/// wrong clock on the sender's side does not pin a thread to the top of the feed.
const MAX_FUTURE_MS: Millis = 24 * 3600 * 1000;

pub struct Store {
    pub(crate) writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next_reader: AtomicUsize,
}

const READERS: usize = 3;
/// How long the app's connections wait for a lock another process holds.
const APP_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(2_000);
/// How long the CLI and MCP server wait for a lock the app holds.
pub const TOOL_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

const SCHEMA: &str = include_str!("schema.sql");

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path.as_ref(), READERS, APP_BUSY_TIMEOUT)
    }

    /// One connection and no reader pool, for short-lived or mostly idle processes
    /// such as the CLI and `birdsong mcp`, which run one query at a time. Every
    /// connection holds its own page cache, so the pool cost memory without
    /// buying them anything.
    ///
    /// These processes wait up to `TOOL_BUSY_TIMEOUT` for the lock: the app may be
    /// in the middle of a long write, such as purging a removed account.
    pub fn open_single(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path.as_ref(), 0, TOOL_BUSY_TIMEOUT)
    }

    fn open_with(path: &Path, readers: usize, busy: std::time::Duration) -> Result<Self> {
        Self::open_inner(path, readers, busy).map_err(|e| damaged(e, path))
    }

    fn open_inner(path: &Path, readers: usize, busy: std::time::Duration) -> Result<Self> {
        let writer = Connection::open(path)?;
        Self::configure(&writer)?;
        writer.busy_timeout(busy)?;
        Self::configure_writer(&writer)?;
        Self::migrate(&writer)?;
        let readers = (0..readers)
            .map(|_| {
                let r = Connection::open_with_flags(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
                )?;
                Self::configure(&r)?;
                r.busy_timeout(busy)?;
                Ok(Mutex::new(r))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { writer: Mutex::new(writer), readers, next_reader: AtomicUsize::new(0) })
    }

    pub fn in_memory() -> Result<Self> {
        let name = format!("file:birdsong-{}?mode=memory&cache=shared", uuid::Uuid::new_v4());
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let writer = Connection::open_with_flags(&name, flags)?;
        Self::configure(&writer)?;
        Self::migrate(&writer)?;
        let readers = (0..READERS)
            .map(|_| {
                let r = Connection::open_with_flags(&name, flags)?;
                Self::configure(&r)?;
                Ok(Mutex::new(r))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { writer: Mutex::new(writer), readers, next_reader: AtomicUsize::new(0) })
    }

    fn migrate(c: &Connection) -> Result<()> {
        c.execute_batch("DROP TRIGGER IF EXISTS messages_fts_au;")?;
        c.execute_batch(SCHEMA)?;
        for (table, column, def) in [
            ("outbox", "envelope", "TEXT"),
            ("outbox", "edited_at", "INTEGER"),
            // Legacy: HTML now lives in message_html; see move_html_out.
            ("messages", "html", "TEXT"),
            ("messages", "reactions", "TEXT"),
            ("messages", "delivered_at", "INTEGER NOT NULL DEFAULT 0"),
            ("messages", "read_at", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let exists: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
                params![table, column],
                |r| r.get(0),
            )?;
            if !exists {
                add_column(c, table, column, def)?;
            }
        }
        c.execute_batch("CREATE INDEX IF NOT EXISTS idx_msg_sent ON messages(sent_at);")?;
        let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < 1 {
            c.execute_batch(
                "UPDATE messages SET read = 1 WHERE read = 0 AND outbound = 0 AND sent_at <=
                   (SELECT MAX(o.sent_at) FROM messages o WHERE o.conversation_id = messages.conversation_id AND o.outbound = 1);
                 PRAGMA user_version = 1;",
            )?;
        }
        Self::move_html_out(c)?;
        Ok(())
    }

    /// Moves email HTML out of the legacy `messages.html` column into `message_html`.
    /// The column stays (always NULL) so an older build sharing the database keeps
    /// working; HTML such a build writes there is picked up at the next open, found
    /// through a partial index that is empty in normal use. The first move, from a
    /// database that kept all its HTML inline, also compacts the file once.
    fn move_html_out(c: &Connection) -> Result<()> {
        c.execute_batch("CREATE INDEX IF NOT EXISTS idx_msg_legacy_html ON messages(id) WHERE html IS NOT NULL;")?;
        let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if !Self::has_legacy_html(c)? {
            if version < 2 {
                c.execute_batch("PRAGMA user_version = 2;")?;
            }
            return Ok(());
        }
        let started = std::time::Instant::now();
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        let mut moved = 0usize;
        {
            let mut read =
                tx.prepare("SELECT id, html FROM messages INDEXED BY idx_msg_legacy_html WHERE html IS NOT NULL")?;
            let mut write = tx.prepare("INSERT OR IGNORE INTO message_html (message_id, html) VALUES (?1, ?2)")?;
            let mut rows = read.query([])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let html: String = row.get(1)?;
                write.execute(params![id, pack_html(&html)])?;
                moved += 1;
            }
        }
        tx.execute_batch("UPDATE messages SET html = NULL WHERE html IS NOT NULL; PRAGMA user_version = 2;")?;
        tx.commit()?;
        if version < 2 {
            Self::compact(c);
        }
        tracing::info!("moved HTML of {moved} emails to its own table in {:?}", started.elapsed());
        Ok(())
    }

    fn has_legacy_html(c: &Connection) -> Result<bool> {
        Ok(c.query_row(
            "SELECT EXISTS (SELECT 1 FROM messages INDEXED BY idx_msg_legacy_html WHERE html IS NOT NULL)",
            [],
            |r| r.get(0),
        )?)
    }

    /// VACUUM after the first HTML move, which frees most of the file, and from
    /// `maintain` when free pages pile up. VACUUM may renumber the rowids the search
    /// index points at, so the index is rebuilt afterwards. Best effort: if another
    /// connection keeps the database busy it stays uncompacted, works the same, and
    /// the next upkeep tries again.
    fn compact(c: &Connection) {
        let result = c.execute_batch(
            "VACUUM;
             INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');
             PRAGMA wal_checkpoint(TRUNCATE);",
        );
        if let Err(e) = result {
            // A failed VACUUM changes nothing, so search still matches the rows.
            tracing::warn!("could not compact the database: {e}");
        }
    }

    /// Reads mostly come straight from the memory-mapped file, so a reader's page cache
    /// only holds pages still in the WAL; 8 MB covers that. The writer keeps a bigger
    /// cache for ingest bursts (FTS updates touch many pages).
    fn configure(c: &Connection) -> Result<()> {
        c.busy_timeout(std::time::Duration::from_millis(2_000))?;
        c.pragma_update(None, "foreign_keys", "ON")?;
        c.pragma_update(None, "cache_size", -8_000)?;
        c.pragma_update(None, "mmap_size", 268_435_456)?;
        c.pragma_update(None, "temp_store", "MEMORY")?;
        Ok(())
    }

    /// The writer runs every connector's ingest, cursor and receipt statements; the
    /// default cache of 16 prepared statements is smaller than that set, so they were
    /// re-prepared as connectors took turns. `journal_size_limit` truncates the WAL
    /// back to 4 MB after a checkpoint instead of leaving it at its high-water mark.
    fn configure_writer(c: &Connection) -> Result<()> {
        c.set_prepared_statement_cache_capacity(64);
        c.pragma_update(None, "cache_size", -16_000)?;
        c.pragma_update(None, "journal_size_limit", 4 * 1024 * 1024)?;
        Ok(())
    }

    /// Periodic upkeep for a long-running process: fold the WAL back into the
    /// database and truncate it. Returns whether the checkpoint completed (it
    /// doesn't while a reader holds an old snapshot; the next run retries).
    /// Hands every idle connection's page cache back to the allocator, for when the app
    /// goes to the background. Connections busy with a query are skipped.
    pub fn release_memory(&self) {
        for c in self.readers.iter().filter_map(|r| r.try_lock()).chain(self.writer.try_lock()) {
            let _ = c.execute_batch("PRAGMA shrink_memory");
        }
    }

    pub fn maintain(&self) -> Result<bool> {
        self.write(|c| {
            if Self::mostly_free(c)? {
                Self::compact(c);
            }
            let busy: i64 = c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
            Ok(busy == 0)
        })
    }

    /// Whether at least a quarter of the file, and 8 MB, is free pages: what a VACUUM
    /// that never ran (busy during the HTML move) or large deletions leave behind.
    fn mostly_free(c: &Connection) -> Result<bool> {
        let page = |name: &str| c.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, i64>(0));
        let (free, total, size) = (page("freelist_count")?, page("page_count")?, page("page_size")?);
        Ok(free.saturating_mul(size) >= 8 << 20 && free.saturating_mul(4) >= total)
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        for r in &self.readers {
            if let Some(c) = r.try_lock() {
                return f(&c);
            }
        }
        let i = self.next_reader.fetch_add(1, Ordering::Relaxed).checked_rem(self.readers.len()).unwrap_or(0);
        match self.readers.get(i) {
            Some(r) => f(&r.lock()),
            None => f(&self.writer.lock()),
        }
    }

    pub(crate) fn write<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        f(&mut self.writer.lock())
    }

    pub fn identifier(parts: &[&str]) -> String {
        let digest = Sha1::digest(parts.join(" ").as_bytes());
        let mut s = hex::encode(digest);
        s.truncate(24);
        s
    }

    pub fn upsert_account(&self, a: &Account) -> Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO accounts (id, kind, label, self_handle, color) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, label = excluded.label,
                   self_handle = excluded.self_handle, color = excluded.color",
                params![a.id, a.kind.as_str(), a.label, a.self_handle, a.color_hex],
            )?;
            Ok(())
        })
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        self.read(|c| {
            let mut s = c.prepare_cached("SELECT * FROM accounts ORDER BY label")?;
            let rows = s.query_map([], |r| {
                Ok(Account {
                    id: r.get("id")?,
                    kind: AccountKind::parse(&r.get::<_, String>("kind")?),
                    label: r.get("label")?,
                    self_handle: r.get("self_handle")?,
                    color_hex: r.get("color")?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn ingest(&self, account_id: &str, kind: AccountKind, m: &IncomingMessage) -> Result<Option<String>> {
        self.ingest_batch(account_id, kind, std::slice::from_ref(m)).map(|mut v| v.pop().flatten())
    }

    pub fn ingest_batch(
        &self,
        account_id: &str,
        kind: AccountKind,
        batch: &[IncomingMessage],
    ) -> Result<Vec<Option<String>>> {
        self.write(|c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut out = Vec::with_capacity(batch.len());
            for m in batch {
                out.push(Self::ingest_one(&tx, account_id, kind, m)?);
            }
            tx.commit()?;
            Ok(out)
        })
    }

    fn ingest_one(c: &Connection, account_id: &str, kind: AccountKind, m: &IncomingMessage) -> Result<Option<String>> {
        let sent_at = clamp_sent_at(m.sent_at, now_millis());
        let conversation_id = Self::identifier(&[account_id, &m.thread_key]);
        let message_id = Self::identifier(&[account_id, &m.external_id]);
        let existing: Option<String> = c
            .prepare_cached("SELECT id FROM messages WHERE account_id = ?1 AND external_id = ?2")?
            .query_row(params![account_id, m.external_id], |r| r.get(0))
            .optional()?;

        let current_title: Option<String> = c
            .prepare_cached("SELECT title FROM conversations WHERE account_id = ?1 AND external_id = ?2")?
            .query_row(params![account_id, m.thread_key], |r| r.get(0))
            .optional()?;
        let refresh_title = current_title.is_some_and(|t| should_refresh_title(&t, &m.thread_title, &m.thread_key));

        c.prepare_cached(
            "INSERT INTO conversations (id, account_id, kind, external_id, title, participants, last_activity)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(account_id, external_id) DO UPDATE SET
               last_activity = MAX(conversations.last_activity, excluded.last_activity),
               title = CASE WHEN conversations.title = '' OR ?8 THEN excluded.title ELSE conversations.title END",
        )?
        .execute(params![
            conversation_id,
            account_id,
            kind.as_str(),
            m.thread_key,
            m.thread_title,
            serde_json::to_string(&m.participants)?,
            sent_at,
            refresh_title
        ])?;

        if let Some(id) = existing {
            // A re-delivery that now carries HTML (the HTML backfill) fills it in once.
            if let Some(html) = &m.html
                && !c.prepare_cached("SELECT 1 FROM message_html WHERE message_id = ?1")?.exists([&id])?
            {
                c.prepare_cached("INSERT INTO message_html (message_id, html) VALUES (?1, ?2)")?.execute(params![id, pack_html(html)])?;
                c.prepare_cached("UPDATE messages SET body = ?1 WHERE id = ?2")?.execute(params![m.body, id])?;
            }
            return Ok(None);
        }

        c.prepare_cached(
            "INSERT INTO messages (id, conversation_id, account_id, external_id, sender_name,
               sender_handle, sent_at, subject, body, outbound, read, attachments)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?
        .execute(params![
            message_id,
            conversation_id,
            account_id,
            m.external_id,
            m.sender_name,
            m.sender_handle,
            sent_at,
            m.subject,
            m.body,
            m.outbound,
            m.read || m.outbound,
            serde_json::to_string(&m.attachments)?,
        ])?;
        if let Some(html) = &m.html {
            c.prepare_cached("INSERT INTO message_html (message_id, html) VALUES (?1, ?2)")?
                .execute(params![message_id, pack_html(html)])?;
        }

        if m.outbound {
            c.prepare_cached("UPDATE messages SET read = 1 WHERE conversation_id = ?1 AND read = 0 AND outbound = 0 AND sent_at <= ?2")?
                .execute(params![conversation_id, sent_at])?;
        } else {
            c.prepare_cached("UPDATE conversations SET archived = 0 WHERE id = ?1")?.execute([&conversation_id])?;
        }
        Self::merge_participants(c, &conversation_id, &m.participants)?;
        Ok(Some(conversation_id))
    }

    fn merge_participants(c: &Connection, conversation_id: &str, incoming: &[String]) -> Result<()> {
        if incoming.is_empty() {
            return Ok(());
        }
        let current: Option<String> = c
            .prepare_cached("SELECT participants FROM conversations WHERE id = ?1")?
            .query_row([conversation_id], |r| r.get(0))
            .optional()?;
        let Some(current) = current else { return Ok(()) };
        let mut merged: std::collections::BTreeSet<String> = decode_list(&current).into_iter().collect();
        let before = merged.len();
        merged.extend(incoming.iter().cloned());
        if merged.len() != before {
            let list: Vec<_> = merged.into_iter().collect();
            c.prepare_cached("UPDATE conversations SET participants = ?1 WHERE id = ?2")?
                .execute(params![serde_json::to_string(&list)?, conversation_id])?;
        }
        Ok(())
    }

    pub fn feed(&self, q: &FeedQuery) -> Result<Vec<FeedItem>> {
        let mut clauses = vec![if q.filter == FeedFilter::Archived { "c.archived = 1" } else { "c.archived = 0" }];
        let mut values: Vec<Value> = Vec::new();
        if q.filter == FeedFilter::Unread {
            match &q.keep {
                Some(id) => {
                    clauses.push("(unread_count > 0 OR c.id = ?)");
                    values.push(Value::Text(id.clone()));
                }
                None => clauses.push("unread_count > 0"),
            }
        }
        if let Some(id) = &q.account_id {
            clauses.push("c.account_id = ?");
            values.push(Value::Text(id.clone()));
        }
        let account_set = q.account_ids.as_ref().map(|ids| match ids.len() {
            0 => "0".to_string(),
            n => format!("c.account_id IN ({})", vec!["?"; n].join(", ")),
        });
        if let (Some(clause), Some(ids)) = (&account_set, &q.account_ids) {
            clauses.push(clause);
            values.extend(ids.iter().map(|id| Value::Text(id.clone())));
        }
        values.push(Value::Integer(q.limit.max(1)));
        let sql = format!(
            "SELECT c.*, a.label AS account_label, a.color AS account_color,
               (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0) AS unread_count,
               substr(l.body, 1, CASE WHEN c.kind = 'email' THEN 4000 ELSE 600 END) AS preview, l.sender_name AS preview_sender,
               COALESCE(l.outbound, 0) AS last_outbound,
               (SELECT json_group_array(json_array(f.sender_handle, f.sender_name)) FROM (
                  SELECT sender_handle, sender_name, MAX(sent_at) AS at FROM (
                    SELECT sender_handle, sender_name, sent_at FROM messages
                    WHERE conversation_id = c.id AND outbound = 0 AND sender_handle != ''
                    ORDER BY sent_at DESC LIMIT 40)
                  GROUP BY sender_handle ORDER BY at DESC LIMIT 3) f) AS faces
             FROM conversations c
             JOIN accounts a ON a.id = c.account_id
             LEFT JOIN messages l ON l.rowid = (
               SELECT rowid FROM messages WHERE conversation_id = c.id ORDER BY sent_at DESC LIMIT 1)
             WHERE {}
             ORDER BY c.last_activity DESC
             LIMIT ?",
            clauses.join(" AND ")
        );
        self.read(|c| {
            let mut s = c.prepare_cached(&sql)?;
            let rows = s.query_map(params_from_iter(values), |r| {
                let conversation = conversation_row(r)?;
                let body = r.get::<_, Option<String>>("preview")?.unwrap_or_default();
                // The quoted message goes before the lines are joined: the line break marks its end.
                let preview = if conversation.kind == AccountKind::Email {
                    one_line(&crate::text::tidy_mail(&body))
                } else {
                    one_line(crate::text::split_reply(&body).1)
                };
                Ok(FeedItem {
                    conversation,
                    account_label: r.get("account_label")?,
                    account_color_hex: r.get("account_color")?,
                    preview,
                    preview_sender: r.get::<_, Option<String>>("preview_sender")?.unwrap_or_default(),
                    last_outbound: r.get::<_, i64>("last_outbound")? != 0,
                    faces: r
                        .get::<_, Option<String>>("faces")?
                        .and_then(|j| serde_json::from_str(&j).ok())
                        .unwrap_or_default(),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn conversation_meta(&self, id: &str) -> Result<Option<Conversation>> {
        self.read(|c| {
            Ok(c.prepare_cached(
                "SELECT c.*, (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0)
                   AS unread_count FROM conversations c WHERE c.id = ?1",
            )?
            .query_row([id], conversation_row)
            .optional()?)
        })
    }

    pub fn conversation(&self, id: &str) -> Result<Option<(Conversation, Vec<Message>)>> {
        self.read(|c| {
            let conv = c
                .prepare_cached(
                    "SELECT c.*, (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0)
                       AS unread_count FROM conversations c WHERE c.id = ?1",
                )?
                .query_row([id], conversation_row)
                .optional()?;
            let Some(conv) = conv else { return Ok(None) };
            let mut s = c.prepare_cached(concat!(
                "SELECT ",
                message_columns!(),
                " FROM messages m WHERE conversation_id = ?1 ORDER BY sent_at ASC"
            ))?;
            let mut msgs: Vec<Message> = s.query_map([id], message_row)?.collect::<rusqlite::Result<_>>()?;
            attach_newest_html(c, &mut msgs)?;
            Ok(Some((conv, msgs)))
        })
    }

    pub fn conversation_tail(&self, id: &str, limit: i64) -> Result<Option<(Conversation, Vec<Message>)>> {
        self.read(|c| {
            let conv = c
                .prepare_cached(
                    "SELECT c.*, (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0)
                       AS unread_count FROM conversations c WHERE c.id = ?1",
                )?
                .query_row([id], conversation_row)
                .optional()?;
            let Some(conv) = conv else { return Ok(None) };
            let mut s = c.prepare_cached(concat!(
                "SELECT * FROM (SELECT m.rowid AS rid, ",
                message_columns!(),
                " FROM messages m WHERE conversation_id = ?1
                                ORDER BY sent_at DESC, m.rowid DESC LIMIT ?2)
                 ORDER BY sent_at ASC, rid ASC"
            ))?;
            let mut msgs: Vec<Message> =
                s.query_map(params![id, limit.max(1)], message_row)?.collect::<rusqlite::Result<_>>()?;
            attach_newest_html(c, &mut msgs)?;
            Ok(Some((conv, msgs)))
        })
    }

    /// The newest messages of a conversation, oldest first: every message from
    /// `from` (a message id) on, and never fewer than the newest `min`. Keeping
    /// `from` fixed lets a reload pick up new messages without the start of the
    /// window sliding forward under the reader. A `from` that is gone counts for
    /// nothing.
    pub fn conversation_window(&self, id: &str, from: Option<&str>, min: usize) -> Result<Option<ThreadPage>> {
        self.read(|c| {
            let conv = c
                .prepare_cached(
                    "SELECT c.*, (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0)
                       AS unread_count FROM conversations c WHERE c.id = ?1",
                )?
                .query_row([id], conversation_row)
                .optional()?;
            let Some(conv) = conv else { return Ok(None) };
            let total: i64 =
                c.prepare_cached("SELECT COUNT(*) FROM messages WHERE conversation_id = ?1")?.query_row([id], |r| r.get(0))?;
            let since: i64 = match from {
                Some(from) => c
                    .prepare_cached(
                        "SELECT COUNT(*) FROM messages m,
                           (SELECT sent_at AS a, rowid AS r FROM messages WHERE id = ?2 AND conversation_id = ?1) k
                         WHERE m.conversation_id = ?1 AND m.sent_at >= k.a AND NOT (m.sent_at = k.a AND m.rowid < k.r)",
                    )?
                    .query_row([id, from], |r| r.get(0))?,
                None => 0,
            };
            let limit = since.max(i64::try_from(min).unwrap_or(i64::MAX)).max(1);
            let mut s = c.prepare_cached(concat!(
                "SELECT * FROM (SELECT m.rowid AS rid, ",
                message_columns!(),
                " FROM messages m WHERE conversation_id = ?1
                                ORDER BY sent_at DESC, m.rowid DESC LIMIT ?2)
                 ORDER BY sent_at ASC, rid ASC"
            ))?;
            let mut messages: Vec<Message> = s.query_map(params![id, limit], message_row)?.collect::<rusqlite::Result<_>>()?;
            attach_newest_html(c, &mut messages)?;
            Ok(Some(ThreadPage { conversation: conv, messages, total: usize::try_from(total).unwrap_or(0) }))
        })
    }

    /// Up to `limit` messages of a conversation sent just before message
    /// `before`, oldest first. Empty when `before` is not in that conversation.
    pub fn messages_before(&self, id: &str, before: &str, limit: usize) -> Result<Vec<Message>> {
        self.read(|c| {
            // Older pages never hold the newest message, so they never need HTML.
            let mut s = c.prepare_cached(concat!(
                "SELECT * FROM (SELECT m.rowid AS rid, ",
                message_columns!(),
                " FROM messages m,
                                  (SELECT sent_at AS a, rowid AS r FROM messages WHERE id = ?2 AND conversation_id = ?1) k
                                WHERE m.conversation_id = ?1 AND m.sent_at <= k.a AND NOT (m.sent_at = k.a AND m.rowid >= k.r)
                                ORDER BY m.sent_at DESC, m.rowid DESC LIMIT ?3)
                 ORDER BY sent_at ASC, rid ASC"
            ))?;
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let rows = s.query_map(params![id, before, limit], message_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn conversation_by_external(&self, account_id: &str, external_id: &str) -> Result<Option<Conversation>> {
        self.read(|c| {
            Ok(c.prepare_cached(
                "SELECT c.*, (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0)
                   AS unread_count FROM conversations c WHERE c.account_id = ?1 AND c.external_id = ?2",
            )?
            .query_row([account_id, external_id], conversation_row)
            .optional()?)
        })
    }

    pub fn search(&self, text: &str, limit: i64) -> Result<Vec<SearchHit>> {
        self.search_in(text, limit, None)
    }

    /// [`Store::search`] over the messages of `accounts` only; `None` for all accounts.
    pub fn search_in(&self, text: &str, limit: i64, accounts: Option<&[String]>) -> Result<Vec<SearchHit>> {
        let m = match_query(text);
        if m.is_empty() {
            return Ok(vec![]);
        }
        // A JSON array, so one cached statement serves any number of accounts.
        let accounts = accounts.map(serde_json::to_string).transpose()?;
        self.read(|c| {
            let mut s = c.prepare_cached(concat!(
                "SELECT ",
                message_columns!(),
                ", c.title AS conversation_title, a.label AS account_label, a.color AS account_color,
                   c.external_id AS conversation_external_id, c.kind AS conversation_kind
                 FROM (SELECT f.rowid AS rid, bm25(messages_fts, 4.0, 1.0, 2.0, 2.0) AS rank, s.sent_at AS at
                       FROM messages_fts f JOIN messages s ON s.rowid = f.rowid
                       WHERE messages_fts MATCH ?1
                         AND (?3 IS NULL OR s.account_id IN (SELECT value FROM json_each(?3)))
                       ORDER BY rank, at DESC
                       LIMIT ?2) hit
                 JOIN messages m ON m.rowid = hit.rid
                 JOIN conversations c ON c.id = m.conversation_id
                 JOIN accounts a ON a.id = m.account_id
                 ORDER BY hit.rank, hit.at DESC"
            ))?;
            let rows = s.query_map(params![m, limit.max(1), accounts], |r| {
                Ok(SearchHit {
                    message: message_row(r)?,
                    conversation_title: r.get("conversation_title")?,
                    account_label: r.get("account_label")?,
                    account_color_hex: r.get("account_color")?,
                    conversation_external_id: r.get("conversation_external_id")?,
                    conversation_kind: AccountKind::parse(&r.get::<_, String>("conversation_kind")?),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn counts(&self) -> Result<InboxCounts> {
        self.counts_in(None)
    }

    /// [`Store::counts`] for the conversations of `accounts` only; `None` for all accounts.
    pub fn counts_in(&self, accounts: Option<&[String]>) -> Result<InboxCounts> {
        let accounts = accounts.map(serde_json::to_string).transpose()?;
        self.read(|c| {
            let (total, mail_total) = c.query_row(
                "SELECT COUNT(*), COALESCE(SUM(kind = 'email'), 0) FROM conversations
                 WHERE archived = 0 AND (?1 IS NULL OR account_id IN (SELECT value FROM json_each(?1)))",
                [&accounts],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let (unread, mail_unread) = c.query_row(
                "SELECT COUNT(*), COALESCE(SUM(kind = 'email'), 0) FROM conversations c
                 WHERE c.archived = 0 AND (?1 IS NULL OR c.account_id IN (SELECT value FROM json_each(?1)))
                   AND EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = c.id AND m.read = 0)",
                [&accounts],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(InboxCounts { total, unread, mail_total, mail_unread })
        })
    }

    pub fn unread_conversations(
        &self,
        kind: Option<AccountKind>,
        external_ids: Option<&[String]>,
    ) -> Result<Vec<UnreadConversation>> {
        let mut sql = String::from(
            "SELECT c.id, c.title, c.kind, COUNT(m.id) AS n FROM conversations c
             JOIN messages m ON m.conversation_id = c.id AND m.read = 0 WHERE c.archived = 0",
        );
        let mut values: Vec<Value> = vec![];
        if let Some(k) = kind {
            sql.push_str(" AND c.kind = ?");
            values.push(Value::Text(k.as_str().into()));
        }
        if let Some(ids) = external_ids {
            if ids.is_empty() {
                return Ok(vec![]);
            }
            let marks = vec!["?"; ids.len()].join(",");
            sql.push_str(&format!(" AND (c.external_id IN ({marks}) OR c.id IN ({marks}))"));
            values.extend(ids.iter().map(|s| Value::Text(s.clone())));
            values.extend(ids.iter().map(|s| Value::Text(s.clone())));
        }
        sql.push_str(" GROUP BY c.id ORDER BY c.last_activity DESC");
        self.read(|c| {
            let mut s = c.prepare(&sql)?;
            let rows = s.query_map(params_from_iter(values), |r| {
                Ok(UnreadConversation {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    kind: AccountKind::parse(&r.get::<_, String>(2)?),
                    unread: r.get(3)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn mark_read(&self, conversation_id: &str, read: bool) -> Result<()> {
        if read {
            return self.exec("UPDATE messages SET read = 1 WHERE conversation_id = ?1 AND read = 0", params![conversation_id]);
        }
        self.exec(
            "UPDATE messages SET read = 0 WHERE id = (SELECT id FROM messages WHERE conversation_id = ?1 AND outbound = 0
                                                      ORDER BY sent_at DESC LIMIT 1)",
            params![conversation_id],
        )
    }

    pub fn set_archived(&self, conversation_id: &str, archived: bool) -> Result<()> {
        self.exec("UPDATE conversations SET archived = ?1 WHERE id = ?2", params![archived, conversation_id])
    }

    pub fn set_muted(&self, conversation_id: &str, muted: bool) -> Result<()> {
        self.exec("UPDATE conversations SET muted = ?1 WHERE id = ?2", params![muted, conversation_id])
    }

    pub fn sync_state(&self, account_id: &str, key: &str) -> Result<Option<String>> {
        self.write(|c| {
            Ok(c.prepare_cached("SELECT value FROM sync_state WHERE account_id = ?1 AND key = ?2")?
                .query_row([account_id, key], |r| r.get(0))
                .optional()?)
        })
    }

    pub fn set_sync_state(&self, account_id: &str, key: &str, value: &str) -> Result<()> {
        self.exec(
            "INSERT INTO sync_state (account_id, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id, key) DO UPDATE SET value = excluded.value
             WHERE value IS NOT excluded.value",
            params![account_id, key, value],
        )
    }

    pub fn amend_message(&self, account_id: &str, external_id: &str, body: &str) -> Result<Option<String>> {
        self.write(|c| {
            let row: Option<(String, String)> = c
                .prepare_cached("SELECT conversation_id, body FROM messages WHERE account_id = ?1 AND external_id = ?2")?
                .query_row([account_id, external_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((conv, old)) = row else { return Ok(None) };
            if old == body {
                return Ok(None);
            }
            c.prepare_cached("UPDATE messages SET body = ?1 WHERE account_id = ?2 AND external_id = ?3")?
                .execute([body, account_id, external_id])?;
            Ok(Some(conv))
        })
    }

    pub fn set_reactions(&self, account_id: &str, external_id: &str, reactions: &[String]) -> Result<Option<String>> {
        self.write(|c| {
            let row: Option<(String, Option<String>)> = c
                .prepare_cached(
                    "SELECT conversation_id, reactions FROM messages WHERE account_id = ?1 AND external_id = ?2",
                )?
                .query_row([account_id, external_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((conv, old)) = row else { return Ok(None) };
            let encoded = if reactions.is_empty() { None } else { Some(serde_json::to_string(reactions)?) };
            if old == encoded {
                return Ok(None);
            }
            c.prepare_cached("UPDATE messages SET reactions = ?1 WHERE account_id = ?2 AND external_id = ?3")?
                .execute(params![encoded, account_id, external_id])?;
            Ok(Some(conv))
        })
    }

    pub fn inbound_since(&self, since: Millis, except_account: &str) -> Result<i64> {
        self.write(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM messages m JOIN conversations c ON c.id = m.conversation_id
                 WHERE m.sent_at > ?1 AND m.outbound = 0 AND c.muted = 0 AND c.archived = 0 AND m.account_id <> ?2",
                params![since, except_account],
                |r| r.get(0),
            )?)
        })
    }

    pub fn set_receipts(&self, account_id: &str, receipts: &[(String, Millis, Millis)]) -> Result<Vec<String>> {
        self.write(|c| {
            let mut changed: Vec<String> = Vec::new();
            let mut s = c.prepare_cached(
                "UPDATE messages SET delivered_at = ?1, read_at = ?2
                 WHERE account_id = ?3 AND external_id = ?4 AND (delivered_at != ?1 OR read_at != ?2)
                 RETURNING conversation_id",
            )?;
            for (ext, delivered, read) in receipts {
                let conv: Option<String> = s.query_row(params![delivered, read, account_id, ext], |r| r.get(0)).optional()?;
                if let Some(conv) = conv
                    && !changed.contains(&conv)
                {
                    changed.push(conv);
                }
            }
            Ok(changed)
        })
    }

    /// One message, without its HTML (see [`Store::message_html`]).
    pub fn message(&self, id: &str) -> Result<Option<Message>> {
        self.read(|c| {
            Ok(c.prepare_cached(concat!("SELECT ", message_columns!(), " FROM messages m WHERE id = ?1"))?
                .query_row([id], message_row)
                .optional()?)
        })
    }

    /// The HTML body of an email, if it has one.
    pub fn message_html(&self, id: &str) -> Result<Option<String>> {
        self.read(|c| html_of(c, id))
    }

    /// External ids and read flags of the newest inbound messages of an account, for
    /// reconciling against the server's flags.
    pub fn inbound_read_states(&self, account_id: &str, limit: i64) -> Result<Vec<(String, bool)>> {
        self.read(|c| {
            let mut s = c.prepare_cached(
                "SELECT external_id, read FROM messages WHERE account_id = ?1 AND outbound = 0
                 ORDER BY sent_at DESC LIMIT ?2",
            )?;
            let rows = s.query_map(params![account_id, limit], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Sets one message's read flag. Returns its conversation id only when the flag changed.
    pub fn set_message_read(&self, account_id: &str, external_id: &str, read: bool) -> Result<Option<String>> {
        self.write(|c| {
            let conv: Option<String> = c
                .prepare_cached(
                    "SELECT conversation_id FROM messages WHERE account_id = ?1 AND external_id = ?2 AND read != ?3",
                )?
                .query_row(params![account_id, external_id, read], |r| r.get(0))
                .optional()?;
            if conv.is_some() {
                c.prepare_cached("UPDATE messages SET read = ?3 WHERE account_id = ?1 AND external_id = ?2")?
                    .execute(params![account_id, external_id, read])?;
            }
            Ok(conv)
        })
    }

    /// Marks every stored inbound message of one conversation sent at or before
    /// `until` as read, in one statement. Returns the conversation id when a flag
    /// changed.
    pub fn mark_read_until(&self, account_id: &str, thread_key: &str, until: Millis) -> Result<Option<String>> {
        self.write(|c| {
            let Some(conv) = c
                .prepare_cached("SELECT id FROM conversations WHERE account_id = ?1 AND external_id = ?2")?
                .query_row([account_id, thread_key], |r| r.get::<_, String>(0))
                .optional()?
            else {
                return Ok(None);
            };
            let n = c
                .prepare_cached(
                    "UPDATE messages SET read = 1 WHERE conversation_id = ?1 AND read = 0 AND outbound = 0 AND sent_at <= ?2",
                )?
                .execute(params![conv, until])?;
            Ok((n > 0).then_some(conv))
        })
    }

    /// Keeps a relation (a reaction or an edit) whose target is not stored yet, so
    /// it can be applied once the target arrives. Relations older than 30 days
    /// are dropped: their target is not coming.
    pub fn remember_relation(
        &self,
        account_id: &str,
        external_id: &str,
        target_id: &str,
        room_id: &str,
        event_json: &str,
    ) -> Result<()> {
        let now = now_millis();
        self.write(|c| {
            c.prepare_cached("DELETE FROM pending_relations WHERE account_id = ?1 AND created_at < ?2")?
                .execute(params![account_id, now - 30 * 24 * 3600 * 1000])?;
            c.prepare_cached(
                "INSERT INTO pending_relations (account_id, external_id, target_id, room_id, event_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(account_id, external_id) DO UPDATE SET event_json = excluded.event_json",
            )?
            .execute(params![account_id, external_id, target_id, room_id, event_json, now])?;
            Ok(())
        })
    }

    /// Kept relations whose target is now stored, oldest first: (relation id, room id, event JSON).
    pub fn ready_relations(&self, account_id: &str, limit: i64) -> Result<Vec<(String, String, String)>> {
        self.write(|c| {
            let mut s = c.prepare_cached(
                "SELECT p.external_id, p.room_id, p.event_json FROM pending_relations p
                 WHERE p.account_id = ?1
                   AND EXISTS (SELECT 1 FROM messages m WHERE m.account_id = ?1 AND m.external_id = p.target_id)
                 ORDER BY p.created_at, p.rowid LIMIT ?2",
            )?;
            let rows = s.query_map(params![account_id, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn clear_relation(&self, account_id: &str, external_id: &str) -> Result<()> {
        self.exec(
            "DELETE FROM pending_relations WHERE account_id = ?1 AND external_id = ?2",
            params![account_id, external_id],
        )
    }

    pub fn remove_message(&self, account_id: &str, external_id: &str) -> Result<Option<String>> {
        self.write(|c| {
            let conv: Option<String> = c
                .prepare_cached("SELECT conversation_id FROM messages WHERE account_id = ?1 AND external_id = ?2")?
                .query_row([account_id, external_id], |r| r.get(0))
                .optional()?;
            if conv.is_some() {
                c.prepare_cached("DELETE FROM messages WHERE account_id = ?1 AND external_id = ?2")?
                    .execute([account_id, external_id])?;
                // Don't leave an empty thread behind in the feed.
                c.prepare_cached(
                    "DELETE FROM conversations WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM messages WHERE conversation_id = ?1)",
                )?
                .execute([conv.as_deref().unwrap_or_default()])?;
            }
            Ok(conv)
        })
    }

    pub fn rename_conversation(&self, account_id: &str, external_id: &str, title: &str) -> Result<()> {
        self.exec(
            "UPDATE conversations SET title = ?1 WHERE account_id = ?2 AND external_id = ?3 AND title != ?1",
            params![title, account_id, external_id],
        )
    }

    pub fn conversations_needing_title(&self, account_id: &str, limit: i64) -> Result<Vec<(String, String)>> {
        self.read(|c| {
            let mut s = c.prepare_cached(
                r"SELECT external_id, title FROM conversations
                  WHERE account_id = ?1 AND kind = 'matrix'
                    AND (title = '' OR title = external_id OR title LIKE '!%:%'
                         OR title LIKE 'discordgo\_%' ESCAPE '\'
                         OR title LIKE 'instagramgo\_%' ESCAPE '\'
                         OR title LIKE '% and %')
                  LIMIT ?2",
            )?;
            let rows = s.query_map(params![account_id, limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn remember_undecrypted(&self, account_id: &str, external_id: &str, room_id: &str, event_json: &str) -> Result<()> {
        self.exec(
            "INSERT INTO pending_decryption (account_id, external_id, room_id, event_json) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account_id, external_id) DO UPDATE SET event_json = excluded.event_json",
            params![account_id, external_id, room_id, event_json],
        )
    }

    pub fn pending_decryption(&self, account_id: &str, limit: i64) -> Result<Vec<(String, String, String)>> {
        self.write(|c| {
            let mut s = c.prepare_cached(
                "SELECT external_id, room_id, event_json FROM pending_decryption WHERE account_id = ?1 LIMIT ?2",
            )?;
            let rows = s.query_map(params![account_id, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn clear_pending_decryption(&self, account_id: &str, external_id: &str) -> Result<()> {
        self.exec(
            "DELETE FROM pending_decryption WHERE account_id = ?1 AND external_id = ?2",
            params![account_id, external_id],
        )
    }

    pub fn pending_decryption_count(&self, account_id: &str) -> Result<i64> {
        self.write(|c| {
            Ok(c.query_row("SELECT COUNT(*) FROM pending_decryption WHERE account_id = ?1", [account_id], |r| r.get(0))?)
        })
    }

    pub fn update_sender_name(&self, account_id: &str, handle: &str, name: &str) -> Result<()> {
        self.exec(
            "UPDATE messages SET sender_name = ?1 WHERE account_id = ?2 AND sender_handle = ?3 AND sender_name != ?1",
            params![name, account_id, handle],
        )
    }

    pub fn delete_messages(&self, account_id: &str) -> Result<()> {
        self.delete_rows_chunked(account_id, PURGE_CHUNK)?;
        self.write(|c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM pending_decryption WHERE account_id = ?1", [account_id])?;
            tx.execute("DELETE FROM pending_relations WHERE account_id = ?1", [account_id])?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Deletes an account's messages, then its conversations, `chunk` rows per
    /// transaction. The writer lock is released and the thread pauses between
    /// chunks, so other connections (the CLI, `birdsong mcp`) get the database in
    /// between instead of failing with "database is locked". Returns the number of
    /// transactions it took.
    pub(crate) fn delete_rows_chunked(&self, account_id: &str, chunk: i64) -> Result<usize> {
        let mut transactions = 0;
        for sql in [
            "DELETE FROM messages WHERE rowid IN (SELECT rowid FROM messages WHERE account_id = ?1 LIMIT ?2)",
            "DELETE FROM conversations WHERE rowid IN (SELECT rowid FROM conversations WHERE account_id = ?1 LIMIT ?2)",
        ] {
            loop {
                let deleted = self.write(|c| {
                    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let n = tx.execute(sql, params![account_id, chunk.max(1)])?;
                    tx.commit()?;
                    Ok(n)
                })?;
                transactions += 1;
                if i64::try_from(deleted).unwrap_or(i64::MAX) < chunk.max(1) {
                    break;
                }
                std::thread::sleep(PURGE_PAUSE);
            }
        }
        Ok(transactions)
    }

    /// Forgets the sync cursors and locked events of an account that has no stored
    /// messages. A removed account's cursors can survive its purge (a connector
    /// still running writes one after the delete), and an account added again with
    /// the same id would then skip its history.
    pub fn forget_stale_state(&self, account_id: &str) -> Result<bool> {
        self.write(|c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let has_rows: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE account_id = ?1)
                     OR EXISTS (SELECT 1 FROM conversations WHERE account_id = ?1)",
                [account_id],
                |r| r.get(0),
            )?;
            if has_rows {
                return Ok(false);
            }
            let mut n = tx.execute("DELETE FROM sync_state WHERE account_id = ?1", [account_id])?;
            n += tx.execute("DELETE FROM pending_decryption WHERE account_id = ?1", [account_id])?;
            n += tx.execute("DELETE FROM pending_relations WHERE account_id = ?1", [account_id])?;
            tx.commit()?;
            Ok(n > 0)
        })
    }

    /// Media URLs and sender handles of an account's messages, so its cached files
    /// can be found after the rows are gone.
    pub fn account_footprint(&self, id: &str) -> Result<crate::storage::AccountFootprint> {
        self.read(|c| {
            let mut media_urls = Vec::new();
            let mut s = c.prepare_cached("SELECT attachments FROM messages WHERE account_id = ?1 AND attachments != '[]'")?;
            for json in s.query_map([id], |r| r.get::<_, String>(0))? {
                let list: Vec<Attachment> = serde_json::from_str(&json?).unwrap_or_default();
                media_urls.extend(list.into_iter().filter_map(|a| a.url));
            }
            let mut s = c.prepare_cached("SELECT DISTINCT sender_handle FROM messages WHERE account_id = ?1")?;
            let sender_handles = s.query_map([id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
            Ok(crate::storage::AccountFootprint { media_urls, sender_handles })
        })
    }

    /// Deletes an account and everything stored for it. Messages and conversations
    /// go first, in chunks (see `delete_rows_chunked`); the rest is small and goes
    /// in one transaction.
    pub fn delete_account(&self, id: &str) -> Result<()> {
        self.delete_rows_chunked(id, PURGE_CHUNK)?;
        self.write(|c| {
            let tx = c.unchecked_transaction()?;
            tx.execute("DELETE FROM sync_state WHERE account_id = ?1", [id])?;
            tx.execute("DELETE FROM pending_relations WHERE account_id = ?1", [id])?;
            // audit_log has no account column: its rows name the draft's "network:title",
            // its title, or the send error. Drop the ones that match this account's drafts.
            tx.execute(
                "DELETE FROM audit_log
                 WHERE action IN ('draft', 'send', 'send-failed', 'reject', 'edit')
                   AND detail IN (SELECT COALESCE(network, '?') || ':' || conversation_title FROM outbox WHERE account_id = ?1
                                  UNION SELECT conversation_title FROM outbox WHERE account_id = ?1
                                  UNION SELECT error FROM outbox WHERE account_id = ?1 AND error IS NOT NULL)",
                [id],
            )?;
            // Every draft of the account, sent and failed included: their bodies are message text.
            tx.execute("DELETE FROM outbox WHERE account_id = ?1", [id])?;
            tx.execute("DELETE FROM pending_decryption WHERE account_id = ?1", [id])?;
            tx.execute("DELETE FROM accounts WHERE id = ?1", [id])?;
            tx.commit()?;
            Ok(())
        })
    }

    fn exec(&self, sql: &str, p: impl rusqlite::Params) -> Result<()> {
        self.write(|c| {
            c.prepare_cached(sql)?.execute(p)?;
            Ok(())
        })
    }
}

/// A message dated more than a day ahead is dated now plus a day.
fn clamp_sent_at(sent_at: Millis, now: Millis) -> Millis {
    sent_at.min(now.saturating_add(MAX_FUTURE_MS))
}

/// Adds a column. Another process that opened the same old database at the same
/// moment may have added it first; that counts as success.
pub(crate) fn add_column(c: &Connection, table: &str, column: &str, def: &str) -> Result<()> {
    match c.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {def}"), []) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("duplicate column name") => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Turns SQLite's "corrupt" and "not a database" errors into `StoreError::Damaged`.
fn damaged(e: StoreError, path: &Path) -> StoreError {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    match e {
        StoreError::Sql(rusqlite::Error::SqliteFailure(f, detail)) if matches!(f.code, DatabaseCorrupt | NotADatabase) => {
            StoreError::Damaged(detail.unwrap_or_else(|| f.to_string()), path.display().to_string())
        }
        other => other,
    }
}

/// Titles a connector falls back to before it knows the real name (room ids,
/// bridge ghost names, "A and B" group guesses). Matches `conversations_needing_title`.
fn placeholder_title(title: &str, key: &str) -> bool {
    let t = title.trim();
    t.is_empty()
        || t == key
        || (t.starts_with('!') && t.contains(':'))
        || t.starts_with("discordgo_")
        || t.starts_with("instagramgo_")
        || t == "(no subject)"
        || t.contains(" and ")
}

/// A re-delivered thread title replaces the stored one when it differs and is not
/// a weaker placeholder than what we already have.
fn should_refresh_title(current: &str, incoming: &str, key: &str) -> bool {
    let incoming = incoming.trim();
    !incoming.is_empty()
        && incoming != current
        && (placeholder_title(current, key) || !placeholder_title(incoming, key))
}

pub(crate) fn decode_list(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_default()
}

fn conversation_row(r: &Row) -> rusqlite::Result<Conversation> {
    Ok(Conversation {
        id: r.get("id")?,
        account_id: r.get("account_id")?,
        kind: AccountKind::parse(&r.get::<_, String>("kind")?),
        external_id: r.get("external_id")?,
        title: r.get("title")?,
        participants: decode_list(&r.get::<_, String>("participants")?),
        last_activity: r.get("last_activity")?,
        unread_count: r.get("unread_count")?,
        archived: r.get::<_, i64>("archived")? != 0,
        muted: r.get::<_, i64>("muted")? != 0,
    })
}


fn html_of(c: &Connection, id: &str) -> Result<Option<String>> {
    let stored: Option<Value> =
        c.prepare_cached("SELECT html FROM message_html WHERE message_id = ?1")?.query_row([id], |r| r.get(0)).optional()?;
    Ok(stored.and_then(unpack_html))
}

/// Email HTML is stored deflated (it shrinks several times over); short HTML stays text.
const PACK_HTML_OVER: usize = 512;

fn pack_html(html: &str) -> Value {
    use std::io::Write as _;
    if html.len() <= PACK_HTML_OVER {
        return Value::Text(html.to_string());
    }
    let mut z = flate2::write::DeflateEncoder::new(Vec::with_capacity(html.len() / 4), flate2::Compression::fast());
    match z.write_all(html.as_bytes()).and_then(|()| z.finish()) {
        Ok(packed) => Value::Blob(packed),
        Err(_) => Value::Text(html.to_string()),
    }
}

fn unpack_html(stored: Value) -> Option<String> {
    use std::io::Read as _;
    match stored {
        Value::Text(s) => Some(s),
        Value::Blob(b) => {
            let mut out = Vec::with_capacity(b.len().saturating_mul(4));
            flate2::read::DeflateDecoder::new(b.as_slice()).read_to_end(&mut out).ok()?;
            Some(String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
        }
        _ => None,
    }
}

/// Thread loads carry HTML only on the newest message: it is the only one the thread
/// view renders as HTML, and HTML is most of an email's size.
fn attach_newest_html(c: &Connection, msgs: &mut [Message]) -> Result<()> {
    if let Some(last) = msgs.last_mut() {
        last.html = html_of(c, &last.id)?;
    }
    Ok(())
}

fn decode_attachments(json: &str) -> Vec<Attachment> {
    if json == "[]" { Vec::new() } else { serde_json::from_str(json).unwrap_or_default() }
}

fn message_row(r: &Row) -> rusqlite::Result<Message> {
    let attachments: String = r.get("attachments")?;
    let reactions: Option<String> = r.get("reactions")?;
    Ok(Message {
        id: r.get("id")?,
        conversation_id: r.get("conversation_id")?,
        account_id: r.get("account_id")?,
        external_id: r.get("external_id")?,
        sender_name: r.get("sender_name")?,
        sender_handle: r.get("sender_handle")?,
        sent_at: r.get("sent_at")?,
        subject: r.get("subject")?,
        body: r.get("body")?,
        outbound: r.get::<_, i64>("outbound")? != 0,
        read: r.get::<_, i64>("read")? != 0,
        attachments: decode_attachments(&attachments),
        html: None,
        reactions: reactions.map(|s| decode_list(&s)).unwrap_or_default(),
        receipt: Receipt::from_times(r.get("delivered_at")?, r.get("read_at")?),
    })
}

pub fn one_line(text: &str) -> String {
    let head: String = text.chars().take(600).collect();
    let collapsed = head.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(220).collect()
}

pub fn match_query(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let terms: Vec<&str> = lower
        .split(|ch: char| !(ch.is_alphanumeric() || "@._-".contains(ch)))
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .collect();
    let quote = |t: &str| format!("\"{}\"", t.replace('"', "\"\""));
    let Some((last, rest)) = terms.split_last() else { return String::new() };
    let mut out: Vec<String> = rest.iter().map(|t| quote(t)).collect();
    out.push(if last.chars().count() >= 2 { format!("{}*", quote(last)) } else { quote(last) });
    out.join(" AND ")
}
