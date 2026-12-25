mod connector;
mod send;
#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow};
use birdsong_core::{Attachment, Millis};
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, ToSql};

use crate::contacts::ContactBook;
use crate::sql::{blob, int, text};
use crate::typedstream::decode_attributed_body;

pub use connector::IMessageConnector;
pub use send::{messages_running, send_imessage};

pub const THREAD_TITLE_PREFIX: &str = "iMessage · ";
pub const APPLE_EPOCH_UNIX: f64 = 978_307_200.0;
const CONTACTS_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Chat {
    pub guid: String,
    pub identifier: String,
    pub title: String,
    pub service: String,
    pub participants: Vec<String>,
    pub last_activity: Millis,
    pub unread: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Item {
    pub row_id: i64,
    pub guid: String,
    pub chat_guid: String,
    pub sender: String,
    pub sender_name: String,
    pub date: Millis,
    pub text: String,
    pub from_me: bool,
    pub read: bool,
    pub attachments: Vec<Attachment>,
}

pub fn apple_date_raw(ms: Millis) -> i64 {
    (((ms as f64) / 1000.0 - APPLE_EPOCH_UNIX) * 1_000_000_000.0) as i64
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tapback {
    pub row_id: i64,
    pub target: String,
    pub kind: i64,
    pub emoji: String,
    pub actor: String,
}

pub fn apple_date_millis(raw: i64) -> Millis {
    let seconds = if raw > 1_000_000_000_000 { raw as f64 / 1_000_000_000.0 } else { raw as f64 };
    let ms = ((seconds + APPLE_EPOCH_UNIX) * 1000.0).round();
    if ms.is_finite() { ms as i64 } else { 0 }
}

pub fn tapback_emoji(kind: i64, custom: &str) -> Option<String> {
    let e = match kind.rem_euclid(1000) {
        0 => "❤️",
        1 => "👍",
        2 => "👎",
        3 => "😂",
        4 => "‼️",
        5 => "❓",
        6 if !custom.is_empty() => custom,
        _ => return None,
    };
    Some(e.to_string())
}

pub fn tapback_target(associated_guid: &str) -> String {
    let tail = associated_guid.rsplit('/').next().unwrap_or(associated_guid);
    tail.strip_prefix("bp:").unwrap_or(tail).to_string()
}

fn clean_body(raw: String, attributed: Option<&[u8]>) -> String {
    let body = if raw.is_empty() { attributed.and_then(decode_attributed_body).unwrap_or_default() } else { raw };
    body.replace('\u{FFFC}', "").trim().to_string()
}

pub fn default_path() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join("Library/Messages/chat.db")
}

pub fn has_access_at(path: &Path) -> bool {
    std::fs::File::open(path).is_ok()
}

pub fn has_access() -> bool {
    has_access_at(&default_path())
}

pub fn access_error(path: &Path) -> Option<String> {
    match std::fs::File::open(path) {
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Some(format!("no Messages database at {}; sign in to Messages on this Mac first", path.display()))
        }
        Err(e) => Some(format!(
            "cannot read the Messages database ({e}); grant Full Disk Access to Birdsong in System Settings › Privacy & Security › Full Disk Access"
        )),
    }
}

enum Contacts {
    Fixed(Arc<ContactBook>),
    Root(PathBuf),
}

pub struct Reader {
    path: PathBuf,
    source: Contacts,
    loaded: Mutex<Option<(Instant, Arc<ContactBook>)>>,
    contacts_ttl: Duration,
}

#[cfg(test)]
thread_local! {
    pub(crate) static QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A message changed after it was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    pub guid: String,
    /// The text to show now; `None` when the message was unsent.
    pub body: Option<String>,
    /// When it last changed (Apple time), to apply each change once.
    pub stamp: i64,
}

pub(crate) struct Page {
    pub items: Vec<Item>,
    pub top: Option<i64>,
    pub scanned: usize,
}

const ITEM_QUERY: &str = "SELECT m.ROWID, m.guid, IFNULL(m.text,''), m.attributedBody, m.date, m.is_from_me, m.is_read,
           IFNULL(h.id,''), m.cache_has_attachments, IFNULL(m.thread_originator_guid,'')
    FROM chat c
    JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID
    JOIN message m ON m.ROWID = cmj.message_id
    LEFT JOIN handle h ON h.ROWID = m.handle_id
    WHERE c.guid = ? AND m.ROWID > ? AND m.associated_message_type = 0";

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        Self::at(default_path(), ContactBook::default_root())
    }

    pub fn at(path: impl Into<PathBuf>, contacts_root: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            source: Contacts::Root(contacts_root.into()),
            loaded: Mutex::new(None),
            contacts_ttl: CONTACTS_TTL,
        }
    }

    pub fn with_contacts(path: impl Into<PathBuf>, contacts: ContactBook) -> Self {
        Self {
            path: path.into(),
            source: Contacts::Fixed(Arc::new(contacts)),
            loaded: Mutex::new(None),
            contacts_ttl: CONTACTS_TTL,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_contacts_ttl(mut self, ttl: Duration) -> Self {
        self.contacts_ttl = ttl;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn contacts(&self) -> Arc<ContactBook> {
        match &self.source {
            Contacts::Fixed(b) => b.clone(),
            Contacts::Root(root) => {
                let mut slot = self.loaded.lock();
                if let Some((at, book)) = slot.as_ref()
                    && at.elapsed() < self.contacts_ttl
                {
                    return book.clone();
                }
                let book = Arc::new(ContactBook::load(root));
                *slot = Some((Instant::now(), book.clone()));
                book
            }
        }
    }

    pub fn photo(&self, handle: &str) -> Option<Vec<u8>> {
        self.contacts().photo(handle).map(<[u8]>::to_vec)
    }

    fn open(&self) -> anyhow::Result<Connection> {
        if let Some(msg) = access_error(&self.path) {
            return Err(anyhow!(msg));
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        #[cfg(test)]
        OPENS.with(|n| n.set(n.get() + 1));
        let db = Connection::open_with_flags(&self.path, flags)
            .map_err(|e| anyhow!("cannot read Messages database ({e}); grant Full Disk Access"))?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.set_prepared_statement_cache_capacity(32);
        Ok(db)
    }

    fn rows<T>(
        db: &Connection,
        sql: &str,
        params: &[&dyn ToSql],
        mut each: impl FnMut(&rusqlite::Row<'_>) -> Option<T>,
    ) -> anyhow::Result<Vec<T>> {
        #[cfg(test)]
        QUERIES.with(|n| n.set(n.get() + 1));
        let mut stmt = db.prepare_cached(sql).map_err(|e| anyhow!("messages query failed: {e}"))?;
        let mut rows = stmt.query(params).map_err(|e| anyhow!("messages query failed: {e}"))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().context("messages query failed")? {
            if let Some(v) = each(row) {
                out.push(v);
            }
        }
        Ok(out)
    }

    pub fn chats(&self, limit: i64) -> anyhow::Result<Vec<Chat>> {
        let names = self.contacts();
        let db = self.open()?;
        Self::chats_in(&db, &names, limit)
    }

    fn fingerprint(db: &Connection) -> anyhow::Result<(i64, i64)> {
        let sql = "SELECT IFNULL(MAX(ROWID), 0),
                   (SELECT COUNT(*) FROM message WHERE is_read = 0 AND is_from_me = 0) FROM message";
        let rows = Self::rows(db, sql, &[], |r| Some((int(r, 0), int(r, 1))))?;
        Ok(rows.first().copied().unwrap_or_default())
    }

    fn chats_in(db: &Connection, names: &ContactBook, limit: i64) -> anyhow::Result<Vec<Chat>> {
        Ok(Self::recent_chats(db, names, None, limit)?.into_iter().map(|(c, _)| c).collect())
    }

    pub(crate) fn recent_chats(
        db: &Connection,
        names: &ContactBook,
        guid: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<(Chat, i64)>> {
        let has_date = Self::rows(
            db,
            "SELECT COUNT(*) FROM pragma_table_info('chat_message_join') WHERE name = 'message_date'",
            &[],
            |r| Some(int(r, 0)),
        )?;
        let latest = if has_date.first().copied().unwrap_or(0) > 0 {
            "COALESCE(NULLIF((SELECT MAX(j.message_date) FROM chat_message_join j WHERE j.chat_id = c.ROWID), 0),
                      (SELECT MAX(m.date) FROM chat_message_join j JOIN message m ON m.ROWID = j.message_id
                       WHERE j.chat_id = c.ROWID))"
        } else {
            "(SELECT MAX(m.date) FROM chat_message_join j JOIN message m ON m.ROWID = j.message_id WHERE j.chat_id = c.ROWID)"
        };
        let sql = format!(
            "SELECT c.ROWID, c.guid, c.chat_identifier, IFNULL(c.display_name,''), IFNULL(c.service_name,''),
                    {latest} AS latest,
                    (SELECT MAX(j.message_id) FROM chat_message_join j WHERE j.chat_id = c.ROWID)
             FROM chat c
             WHERE (?1 IS NULL OR c.guid = ?1) AND EXISTS (SELECT 1 FROM chat_message_join j WHERE j.chat_id = c.ROWID)
             ORDER BY latest DESC LIMIT ?2"
        );
        let raw = Self::rows(db, &sql, &[&guid, &limit], |r| {
            Some((int(r, 0), text(r, 1), text(r, 2), text(r, 3), text(r, 4), int(r, 5), int(r, 6)))
        })?;
        let ids = serde_json::to_string(&raw.iter().map(|r| r.0).collect::<Vec<_>>())?;
        let mut unread: HashMap<i64, i64> = HashMap::new();
        Self::rows(
            db,
            "SELECT j.chat_id, COUNT(*) FROM message m CROSS JOIN chat_message_join j ON j.message_id = m.ROWID
             WHERE m.is_read = 0 AND m.is_from_me = 0 AND j.chat_id IN (SELECT value FROM json_each(?))
             GROUP BY j.chat_id",
            &[&ids],
            |r| {
                unread.insert(int(r, 0), int(r, 1));
                None::<()>
            },
        )?;
        let mut handles: HashMap<i64, Vec<String>> = HashMap::new();
        Self::rows(
            db,
            "SELECT chj.chat_id, h.id FROM chat_handle_join chj JOIN handle h ON h.ROWID = chj.handle_id
             WHERE chj.chat_id IN (SELECT value FROM json_each(?)) ORDER BY chj.chat_id, chj.handle_id",
            &[&ids],
            |r| {
                handles.entry(int(r, 0)).or_default().push(text(r, 1));
                None::<()>
            },
        )?;
        let mut out = Vec::with_capacity(raw.len());
        for (rowid, guid, identifier, display, service, date, top) in raw {
            let handles = handles.remove(&rowid).unwrap_or_default();
            let title = if !display.is_empty() {
                display
            } else if handles.is_empty() {
                names.name(&identifier)
            } else {
                handles.iter().map(|h| names.name(h)).collect::<Vec<_>>().join(", ")
            };
            let chat = Chat {
                guid,
                identifier,
                title,
                service,
                participants: handles,
                last_activity: apple_date_millis(date),
                unread: unread.get(&rowid).copied().unwrap_or(0),
            };
            out.push((chat, top));
        }
        Ok(out)
    }

    pub fn chat(&self, guid: &str) -> anyhow::Result<Option<Chat>> {
        let names = self.contacts();
        let db = self.open()?;
        Ok(Self::recent_chats(&db, &names, Some(guid), 1)?.into_iter().next().map(|(c, _)| c))
    }

    pub fn tapbacks(&self, chat_guid: &str, after_row_id: i64) -> anyhow::Result<Vec<Tapback>> {
        Self::tapbacks_in(&self.open()?, chat_guid, after_row_id, i64::MAX)
    }

    fn tapback(r: &rusqlite::Row<'_>) -> Tapback {
        Tapback {
            row_id: int(r, 0),
            target: tapback_target(&text(r, 1)),
            kind: int(r, 2),
            emoji: text(r, 3),
            actor: if int(r, 4) != 0 { "me".into() } else { text(r, 5) },
        }
    }

    fn tapbacks_in(db: &Connection, chat_guid: &str, after_row_id: i64, upto: i64) -> anyhow::Result<Vec<Tapback>> {
        let sql = "SELECT m.ROWID, IFNULL(m.associated_message_guid,''), m.associated_message_type,
                   IFNULL(m.associated_message_emoji,''), m.is_from_me, IFNULL(h.id,'')
            FROM chat c
            JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID
            JOIN message m ON m.ROWID = cmj.message_id
            LEFT JOIN handle h ON h.ROWID = m.handle_id
            WHERE c.guid = ? AND m.ROWID > ? AND m.ROWID <= ? AND m.associated_message_type BETWEEN 2000 AND 3999
            ORDER BY m.ROWID ASC";
        Self::rows(db, sql, &[&chat_guid, &after_row_id, &upto], |r| Some(Self::tapback(r)))
    }

    pub(crate) fn tapbacks_between(db: &Connection, after_row_id: i64, upto: i64) -> anyhow::Result<Vec<(String, Tapback)>> {
        let sql = "SELECT m.ROWID, IFNULL(m.associated_message_guid,''), m.associated_message_type,
                   IFNULL(m.associated_message_emoji,''), m.is_from_me, IFNULL(h.id,''), c.guid
            FROM message m
            CROSS JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
            JOIN chat c ON c.ROWID = cmj.chat_id
            LEFT JOIN handle h ON h.ROWID = m.handle_id
            WHERE m.ROWID > ? AND m.ROWID <= ? AND m.associated_message_type BETWEEN 2000 AND 3999
            ORDER BY m.ROWID ASC";
        Self::rows(db, sql, &[&after_row_id, &upto], |r| Some((text(r, 6), Self::tapback(r))))
    }

    pub fn messages(&self, chat_guid: &str, limit: i64, after_row_id: i64) -> anyhow::Result<Vec<Item>> {
        let names = self.contacts();
        let db = self.open()?;
        Ok(Self::page_in(&db, &names, chat_guid, after_row_id, limit, true)?.items)
    }

    fn page_in(
        db: &Connection,
        names: &ContactBook,
        chat_guid: &str,
        after_row_id: i64,
        limit: i64,
        newest: bool,
    ) -> anyhow::Result<Page> {
        let order = if newest { "m.date DESC" } else { "m.ROWID ASC" };
        let sql = format!("{ITEM_QUERY} ORDER BY {order} LIMIT ?");
        let mut pending = Self::rows(db, &sql, &[&chat_guid, &after_row_id, &limit], |r| {
            Some((
                int(r, 0),
                text(r, 1),
                text(r, 2),
                blob(r, 3),
                int(r, 4),
                int(r, 5) != 0,
                int(r, 6) != 0,
                text(r, 7),
                int(r, 8) != 0,
                text(r, 9),
            ))
        })?;
        if newest {
            pending.reverse();
        }
        let top = pending.iter().map(|p| p.0).max();
        let scanned = pending.len();
        let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
        let mut out = Vec::with_capacity(pending.len());
        for (rowid, guid, raw, attributed, date, from_me, is_read, handle, has_files, origin) in pending {
            let files = if has_files {
                Self::rows(
                    db,
                    "SELECT IFNULL(a.transfer_name, a.filename), IFNULL(a.mime_type,''), a.total_bytes, IFNULL(a.filename,'')
                     FROM message_attachment_join maj JOIN attachment a ON a.ROWID = maj.attachment_id
                     WHERE maj.message_id = ?",
                    &[&rowid],
                    |r| {
                        let raw_path = text(r, 3);
                        let local = match raw_path.strip_prefix('~') {
                            Some(rest) => format!("{home}{rest}"),
                            None => raw_path,
                        };
                        Some(Attachment {
                            filename: text(r, 0),
                            mime_type: text(r, 1),
                            size: int(r, 2),
                            url: file_url(&local),
                            ..Default::default()
                        })
                    },
                )?
            } else {
                Vec::new()
            };
            let mut body = clean_body(raw, attributed.as_deref());
            if body.is_empty() && files.is_empty() {
                continue;
            }
            if !origin.is_empty()
                && let Some((who, quoted)) = Self::original(db, &origin, names)
            {
                body = birdsong_core::text::with_reply(&body, &who, &quoted);
            }
            out.push(Item {
                row_id: rowid,
                guid,
                chat_guid: chat_guid.to_string(),
                sender: if from_me { "me".into() } else { handle.clone() },
                sender_name: if from_me { "me".into() } else { names.name(&handle) },
                date: apple_date_millis(date),
                text: body,
                from_me,
                read: is_read || from_me,
                attachments: files,
            });
        }
        Ok(Page { items: out, top, scanned })
    }

    fn original(db: &Connection, guid: &str, names: &ContactBook) -> Option<(String, String)> {
        let rows = Self::rows(
            db,
            "SELECT IFNULL(m.text,''), m.attributedBody, m.is_from_me, IFNULL(h.id,'')
             FROM message m LEFT JOIN handle h ON h.ROWID = m.handle_id WHERE m.guid = ?",
            &[&guid],
            |r| Some((text(r, 0), blob(r, 1), int(r, 2) != 0, text(r, 3))),
        )
        .ok()?;
        let (raw, attributed, from_me, handle) = rows.into_iter().next()?;
        let quoted = clean_body(raw, attributed.as_deref());
        let quoted = if quoted.is_empty() { "Attachment".to_string() } else { quoted };
        Some((if from_me { "You".into() } else { names.name(&handle) }, quoted))
    }

    /// The query for messages edited or unsent after `?1` (a ROWID), or `None`
    /// when this chat.db has neither `date_edited` nor `date_retracted` (before
    /// macOS 13). Built once per open database.
    pub(crate) fn changes_query(db: &Connection) -> anyhow::Result<Option<String>> {
        let has = |column: &str| -> anyhow::Result<bool> {
            let n = Self::rows(db, "SELECT COUNT(*) FROM pragma_table_info('message') WHERE name = ?", &[&column], |r| Some(int(r, 0)))?;
            Ok(n.first().copied().unwrap_or(0) > 0)
        };
        let edited = if has("date_edited")? { "IFNULL(m.date_edited, 0)" } else { "0" };
        let retracted = if has("date_retracted")? { "IFNULL(m.date_retracted, 0)" } else { "0" };
        if edited == "0" && retracted == "0" {
            return Ok(None);
        }
        Ok(Some(format!(
            "SELECT m.guid, IFNULL(m.text,''), m.attributedBody, {edited}, {retracted},
                    IFNULL(m.thread_originator_guid,''), m.cache_has_attachments
             FROM message m
             WHERE m.ROWID > ? AND m.associated_message_type = 0 AND ({edited} > 0 OR {retracted} > 0)"
        )))
    }

    /// Messages after ROWID `after` that were edited or unsent, with what to show
    /// now: the new text, or `None` for an unsent message. Messages can only be
    /// edited or unsent for minutes after sending, so callers pass a recent ROWID
    /// and the scan stays short.
    pub(crate) fn changes_in(db: &Connection, sql: &str, names: &ContactBook, after: i64) -> anyhow::Result<Vec<Change>> {
        let raw = Self::rows(db, sql, &[&after], |r| {
            Some((text(r, 0), text(r, 1), blob(r, 2), int(r, 3), int(r, 4), text(r, 5), int(r, 6) != 0))
        })?;
        Ok(raw
            .into_iter()
            .filter_map(|(guid, raw, attributed, edited, retracted, origin, has_files)| {
                // An unsent message keeps its row with the text gone.
                let emptied = raw.is_empty() && attributed.is_none() && !has_files;
                let unsent = retracted > 0 || emptied;
                let stamp = edited.max(retracted);
                if unsent {
                    return Some(Change { guid, body: None, stamp });
                }
                let mut body = clean_body(raw, attributed.as_deref());
                if body.is_empty() {
                    // Text this reader cannot decode is no reason to blank the message.
                    return None;
                }
                if !origin.is_empty()
                    && let Some((who, quoted)) = Self::original(db, &origin, names)
                {
                    body = birdsong_core::text::with_reply(&body, &who, &quoted);
                }
                Some(Change { guid, body: Some(body), stamp })
            })
            .collect())
    }

    pub fn receipts(&self, since: Millis) -> anyhow::Result<Vec<(String, Millis, Millis)>> {
        Self::receipts_in(&self.open()?, since)
    }

    fn receipts_in(db: &Connection, since: Millis) -> anyhow::Result<Vec<(String, Millis, Millis)>> {
        let since = apple_date_raw(since);
        Self::rows(
            db,
            "SELECT guid, date_delivered, date_read FROM message
             WHERE is_from_me = 1 AND date > ? AND (date_delivered > 0 OR date_read > 0)",
            &[&since],
            |r| {
                let at = |i: usize| match int(r, i) {
                    0 => 0,
                    v => apple_date_millis(v),
                };
                Some((text(r, 0), at(1), at(2)))
            },
        )
    }

    pub fn sent_files_since(&self, chat_guid: &str, since: Millis) -> anyhow::Result<i64> {
        let db = self.open()?;
        let since = apple_date_raw(since);
        let n = Self::rows(
            &db,
            "SELECT COUNT(*) FROM message m
             JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
             JOIN chat c ON c.ROWID = cmj.chat_id
             JOIN message_attachment_join maj ON maj.message_id = m.ROWID
             WHERE c.guid = ? AND m.is_from_me = 1 AND m.date >= ?",
            &[&chat_guid, &since],
            |r| Some(int(r, 0)),
        )?;
        Ok(n.first().copied().unwrap_or(0))
    }

    pub fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<Item>> {
        let lowered = query.to_lowercase();
        let terms: Vec<String> = lowered.split_whitespace().map(str::to_string).collect();
        let Some(key) = longest_first(&terms) else { return Ok(Vec::new()) };
        let names = self.contacts();
        let whole = crate::fold::normalize(query);
        let db = self.open()?;
        let handles = Self::rows(&db, "SELECT id FROM handle", &[], |r| Some(text(r, 0)))?;
        let senders: Vec<String> = handles
            .into_iter()
            .filter(|h| crate::fold::normalize(&names.name(h)).contains(&whole) || h.to_lowercase().contains(&lowered))
            .collect();
        let capital = capitalize_first(&key);
        let marks = if senders.is_empty() {
            String::new()
        } else {
            format!(" OR h.id IN ({})", vec!["?"; senders.len()].join(","))
        };
        let sql = format!(
            "SELECT m.ROWID, m.guid, IFNULL(m.text,''), m.attributedBody, m.date, m.is_from_me, m.is_read,
                   IFNULL(h.id,''), c.guid
            FROM message m
            JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
            JOIN chat c ON c.ROWID = cmj.chat_id
            LEFT JOIN handle h ON h.ROWID = m.handle_id
            WHERE m.associated_message_type = 0 AND (m.text LIKE ? OR instr(m.attributedBody, CAST(? AS BLOB)) > 0
                  OR instr(m.attributedBody, CAST(? AS BLOB)) > 0 OR instr(m.attributedBody, CAST(? AS BLOB)) > 0{marks})
            ORDER BY m.date DESC LIMIT ?"
        );
        let like = format!("%{key}%");
        let upper = key.to_uppercase();
        let fetch = i64::try_from(limit.saturating_mul(5)).unwrap_or(i64::MAX);
        let mut params: Vec<&dyn ToSql> = vec![&like, &key, &capital, &upper];
        for s in &senders {
            params.push(s);
        }
        params.push(&fetch);
        let mut out = Self::rows(&db, &sql, &params, |r| {
            let handle = text(r, 7);
            let from_me = int(r, 5) != 0;
            let body = clean_body(text(r, 2), blob(r, 3).as_deref());
            let lower = body.to_lowercase();
            let text_hit = terms.iter().all(|t| lower.contains(t.as_str()));
            if !(text_hit || (!from_me && senders.contains(&handle))) || body.is_empty() {
                return None;
            }
            Some(Item {
                row_id: int(r, 0),
                guid: text(r, 1),
                chat_guid: text(r, 8),
                sender: if from_me { "me".into() } else { handle.clone() },
                sender_name: if from_me { "me".into() } else { names.name(&handle) },
                date: apple_date_millis(int(r, 4)),
                text: body,
                from_me,
                read: int(r, 6) != 0 || from_me,
                attachments: Vec::new(),
            })
        })?;
        out.truncate(limit);
        Ok(out)
    }

    pub fn titles(&self, limit: i64) -> HashMap<String, String> {
        let mut map = HashMap::new();
        for c in self.chats(limit).unwrap_or_default() {
            map.entry(c.guid).or_insert(c.title);
        }
        map
    }
}

fn longest_first(terms: &[String]) -> Option<String> {
    let mut best: Option<&String> = None;
    for t in terms {
        if best.is_none_or(|b| b.chars().count() < t.chars().count()) {
            best = Some(t);
        }
    }
    best.cloned()
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(f) => f.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn file_url(local: &str) -> Option<String> {
    if local.is_empty() {
        return None;
    }
    url::Url::from_file_path(local).ok().map(String::from)
}
