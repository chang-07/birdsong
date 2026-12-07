use std::path::Path;

use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params, params_from_iter, types::Value};
use sha1::{Digest, Sha1};

use crate::model::*;

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

pub struct Store {
    pub(crate) writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next_reader: AtomicUsize,
}

const READERS: usize = 3;

const SCHEMA: &str = include_str!("schema.sql");

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let writer = Connection::open(path)?;
        Self::configure(&writer)?;
        Self::migrate(&writer)?;
        let readers = (0..READERS)
            .map(|_| {
                let r = Connection::open_with_flags(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
                )?;
                Self::configure(&r)?;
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
                c.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {def}"), [])?;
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
        Ok(())
    }

    fn configure(c: &Connection) -> Result<()> {
        c.busy_timeout(std::time::Duration::from_millis(2_000))?;
        c.pragma_update(None, "foreign_keys", "ON")?;
        c.pragma_update(None, "cache_size", -32_000)?;
        c.pragma_update(None, "mmap_size", 268_435_456)?;
        c.pragma_update(None, "temp_store", "MEMORY")?;
        Ok(())
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        for r in &self.readers {
            if let Some(c) = r.try_lock() {
                return f(&c);
            }
        }
        let i = self.next_reader.fetch_add(1, Ordering::Relaxed) % self.readers.len();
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
        let conversation_id = Self::identifier(&[account_id, &m.thread_key]);
        let message_id = Self::identifier(&[account_id, &m.external_id]);
        let exists = c
            .prepare_cached("SELECT 1 FROM messages WHERE account_id = ?1 AND external_id = ?2")?
            .exists(params![account_id, m.external_id])?;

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
            m.sent_at,
            refresh_title
        ])?;

        if exists {
            if let Some(html) = &m.html {
                c.prepare_cached(
                    "UPDATE messages SET html = ?1, body = ?2 WHERE account_id = ?3 AND external_id = ?4 AND html IS NULL",
                )?
                .execute(params![html, m.body, account_id, m.external_id])?;
            }
            return Ok(None);
        }

        c.prepare_cached(
            "INSERT INTO messages (id, conversation_id, account_id, external_id, sender_name,
               sender_handle, sent_at, subject, body, outbound, read, attachments, html)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )?
        .execute(params![
            message_id,
            conversation_id,
            account_id,
            m.external_id,
            m.sender_name,
            m.sender_handle,
            m.sent_at,
            m.subject,
            m.body,
            m.outbound,
            m.read || m.outbound,
            serde_json::to_string(&m.attachments)?,
            m.html
        ])?;

        if m.outbound {
            c.prepare_cached("UPDATE messages SET read = 1 WHERE conversation_id = ?1 AND read = 0 AND outbound = 0 AND sent_at <= ?2")?
                .execute(params![conversation_id, m.sent_at])?;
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
            clauses.push("unread_count > 0");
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
               substr(l.body, 1, 600) AS preview, l.sender_name AS preview_sender,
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
                Ok(FeedItem {
                    conversation: conversation_row(r)?,
                    account_label: r.get("account_label")?,
                    account_color_hex: r.get("account_color")?,
                    preview: one_line(&r.get::<_, Option<String>>("preview")?.unwrap_or_default()),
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
            let mut s = c.prepare_cached("SELECT * FROM messages WHERE conversation_id = ?1 ORDER BY sent_at ASC")?;
            let msgs = s.query_map([id], message_row)?.collect::<rusqlite::Result<_>>()?;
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
            let mut s = c.prepare_cached(
                "SELECT * FROM (SELECT rowid AS rid, * FROM messages WHERE conversation_id = ?1
                                ORDER BY sent_at DESC, rowid DESC LIMIT ?2)
                 ORDER BY sent_at ASC, rid ASC",
            )?;
            let msgs = s.query_map(params![id, limit.max(1)], message_row)?.collect::<rusqlite::Result<_>>()?;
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
            let mut s = c.prepare_cached(
                "SELECT * FROM (SELECT rowid AS rid, * FROM messages WHERE conversation_id = ?1
                                ORDER BY sent_at DESC, rowid DESC LIMIT ?2)
                 ORDER BY sent_at ASC, rid ASC",
            )?;
            let messages = s.query_map(params![id, limit], message_row)?.collect::<rusqlite::Result<_>>()?;
            Ok(Some(ThreadPage { conversation: conv, messages, total: usize::try_from(total).unwrap_or(0) }))
        })
    }

    /// Up to `limit` messages of a conversation sent just before message
    /// `before`, oldest first. Empty when `before` is not in that conversation.
    pub fn messages_before(&self, id: &str, before: &str, limit: usize) -> Result<Vec<Message>> {
        self.read(|c| {
            let mut s = c.prepare_cached(
                "SELECT * FROM (SELECT m.rowid AS rid, m.* FROM messages m,
                                  (SELECT sent_at AS a, rowid AS r FROM messages WHERE id = ?2 AND conversation_id = ?1) k
                                WHERE m.conversation_id = ?1 AND m.sent_at <= k.a AND NOT (m.sent_at = k.a AND m.rowid >= k.r)
                                ORDER BY m.sent_at DESC, m.rowid DESC LIMIT ?3)
                 ORDER BY sent_at ASC, rid ASC",
            )?;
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
        let m = match_query(text);
        if m.is_empty() {
            return Ok(vec![]);
        }
        self.read(|c| {
            let mut s = c.prepare_cached(
                "SELECT m.*, c.title AS conversation_title, a.label AS account_label, a.color AS account_color,
                   c.external_id AS conversation_external_id, c.kind AS conversation_kind
                 FROM (SELECT f.rowid AS rid, bm25(messages_fts, 4.0, 1.0, 2.0, 2.0) AS rank, s.sent_at AS at
                       FROM messages_fts f JOIN messages s ON s.rowid = f.rowid
                       WHERE messages_fts MATCH ?1
                       ORDER BY rank, at DESC
                       LIMIT ?2) hit
                 JOIN messages m ON m.rowid = hit.rid
                 JOIN conversations c ON c.id = m.conversation_id
                 JOIN accounts a ON a.id = m.account_id
                 ORDER BY hit.rank, hit.at DESC",
            )?;
            let rows = s.query_map(params![m, limit.max(1)], |r| {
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
        self.read(|c| {
            let total = c.query_row("SELECT COUNT(*) FROM conversations WHERE archived = 0", [], |r| r.get(0))?;
            let unread = c.query_row(
                "SELECT COUNT(DISTINCT m.conversation_id) FROM messages m
                 JOIN conversations c ON c.id = m.conversation_id WHERE m.read = 0 AND c.archived = 0",
                [],
                |r| r.get(0),
            )?;
            Ok(InboxCounts { total, unread })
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
             ON CONFLICT(account_id, key) DO UPDATE SET value = excluded.value",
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

    pub fn message(&self, id: &str) -> Result<Option<Message>> {
        self.read(|c| Ok(c.prepare_cached("SELECT * FROM messages WHERE id = ?1")?.query_row([id], message_row).optional()?))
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
        self.write(|c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM messages WHERE account_id = ?1", [account_id])?;
            tx.execute("DELETE FROM conversations WHERE account_id = ?1", [account_id])?;
            tx.execute("DELETE FROM pending_decryption WHERE account_id = ?1", [account_id])?;
            tx.commit()?;
            Ok(())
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

    pub fn delete_account(&self, id: &str) -> Result<()> {
        self.write(|c| {
            let tx = c.unchecked_transaction()?;
            tx.execute("DELETE FROM sync_state WHERE account_id = ?1", [id])?;
            tx.execute("DELETE FROM outbox WHERE account_id = ?1 AND status IN ('pending', 'approved')", [id])?;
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
        attachments: serde_json::from_str(&attachments).unwrap_or_default(),
        html: r.get("html")?,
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
