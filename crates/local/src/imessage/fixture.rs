use std::path::Path;

use rusqlite::{Connection, params};

pub const SCHEMA: &str = "
CREATE TABLE handle (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, service TEXT);
CREATE TABLE chat (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, chat_identifier TEXT,
    service_name TEXT, display_name TEXT);
CREATE TABLE message (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, text TEXT,
    attributedBody BLOB, handle_id INTEGER DEFAULT 0, date INTEGER, is_from_me INTEGER DEFAULT 0,
    is_read INTEGER DEFAULT 0, cache_has_attachments INTEGER DEFAULT 0, associated_message_guid TEXT,
    associated_message_type INTEGER DEFAULT 0, associated_message_emoji TEXT,
    date_delivered INTEGER DEFAULT 0, date_read INTEGER DEFAULT 0, thread_originator_guid TEXT);
CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER, UNIQUE(chat_id, handle_id));
CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER, message_date INTEGER DEFAULT 0,
    PRIMARY KEY (chat_id, message_id));
CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT, filename TEXT, mime_type TEXT,
    transfer_name TEXT, total_bytes INTEGER DEFAULT 0);
CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER, UNIQUE(message_id, attachment_id));
CREATE INDEX chat_message_join_idx_message_date_id_chat_id ON chat_message_join(chat_id, message_date, message_id);
CREATE INDEX chat_message_join_idx_message_date_and_id ON chat_message_join(message_date, message_id);
CREATE INDEX chat_message_join_idx_message_id_only ON chat_message_join(message_id);
CREATE INDEX chat_message_join_idx_chat_id ON chat_message_join(chat_id);
CREATE INDEX chat_handle_join_idx_handle_id ON chat_handle_join(handle_id);
CREATE INDEX message_attachment_join_idx_message_id ON message_attachment_join(message_id);
CREATE INDEX message_idx_date ON message(date);
CREATE INDEX message_idx_handle ON message(handle_id, date);
CREATE INDEX message_idx_is_read ON message(is_read, is_from_me);
CREATE INDEX message_idx_thread_originator_guid ON message(thread_originator_guid);
CREATE INDEX message_idx_associated_message2 ON message(associated_message_guid) WHERE associated_message_guid IS NOT NULL;
CREATE INDEX handle_idx_id ON handle(id, rowid);
CREATE INDEX chat_idx_chat_identifier ON chat(chat_identifier);
";

pub struct Fixture {
    pub db: Connection,
}

#[derive(Default)]
pub struct Msg<'a> {
    pub guid: &'a str,
    pub text: Option<&'a str>,
    pub attributed: Option<Vec<u8>>,
    pub handle: i64,
    pub date: i64,
    pub from_me: bool,
    pub read: bool,
    pub assoc: Option<(&'a str, i64, Option<&'a str>)>,
}


impl Fixture {
    pub fn create(path: &Path) -> Self {
        let db = Connection::open(path).unwrap();
        db.pragma_update(None, "journal_mode", "wal").unwrap();
        db.execute_batch(SCHEMA).unwrap();
        Self { db }
    }

    pub fn handle(&self, id: &str) -> i64 {
        self.db.execute("INSERT INTO handle (id, service) VALUES (?1, 'iMessage')", [id]).unwrap();
        self.db.last_insert_rowid()
    }

    pub fn chat(&self, guid: &str, identifier: &str, display: Option<&str>, handles: &[i64]) -> i64 {
        self.db
            .execute(
                "INSERT INTO chat (guid, chat_identifier, service_name, display_name) VALUES (?1, ?2, 'iMessage', ?3)",
                params![guid, identifier, display],
            )
            .unwrap();
        let id = self.db.last_insert_rowid();
        for h in handles {
            self.db.execute("INSERT INTO chat_handle_join VALUES (?1, ?2)", [id, *h]).unwrap();
        }
        id
    }

    pub fn message(&self, chat: i64, m: Msg<'_>) -> i64 {
        let (ag, at, ae) = m.assoc.map_or((None, 0, None), |(g, t, e)| (Some(g), t, e));
        self.db
            .execute(
                "INSERT INTO message (guid, text, attributedBody, handle_id, date, is_from_me, is_read,
                 associated_message_guid, associated_message_type, associated_message_emoji)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![m.guid, m.text, m.attributed, m.handle, m.date, m.from_me, m.read, ag, at, ae],
            )
            .unwrap();
        let id = self.db.last_insert_rowid();
        self.db
            .execute("INSERT INTO chat_message_join (chat_id, message_id, message_date) VALUES (?1, ?2, ?3)", [chat, id, m.date])
            .unwrap();
        id
    }

    pub fn attach(&self, message: i64, filename: Option<&str>, transfer: Option<&str>, mime: Option<&str>, size: i64) {
        self.db
            .execute(
                "INSERT INTO attachment (guid, filename, mime_type, transfer_name, total_bytes) VALUES ('att', ?1, ?2, ?3, ?4)",
                params![filename, mime, transfer, size],
            )
            .unwrap();
        let a = self.db.last_insert_rowid();
        self.db.execute("INSERT INTO message_attachment_join VALUES (?1, ?2)", [message, a]).unwrap();
        self.db.execute("UPDATE message SET cache_has_attachments = 1 WHERE ROWID = ?1", [message]).unwrap();
    }
}

pub const NS: i64 = 1_000_000_000;
