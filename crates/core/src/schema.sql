PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS accounts (
  id          TEXT PRIMARY KEY,
  kind        TEXT NOT NULL,
  label       TEXT NOT NULL,
  self_handle TEXT NOT NULL,
  color       TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS conversations (
  id            TEXT PRIMARY KEY,
  account_id    TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  kind          TEXT NOT NULL,
  external_id   TEXT NOT NULL,
  title         TEXT NOT NULL,
  participants  TEXT NOT NULL DEFAULT '[]',
  last_activity INTEGER NOT NULL DEFAULT 0,
  archived      INTEGER NOT NULL DEFAULT 0,
  muted         INTEGER NOT NULL DEFAULT 0,
  UNIQUE (account_id, external_id)
);
CREATE INDEX IF NOT EXISTS idx_conv_activity ON conversations(archived, last_activity DESC);

CREATE TABLE IF NOT EXISTS messages (
  id              TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
  account_id      TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  external_id     TEXT NOT NULL,
  sender_name     TEXT NOT NULL,
  sender_handle   TEXT NOT NULL,
  sent_at         INTEGER NOT NULL,
  subject         TEXT,
  body            TEXT NOT NULL DEFAULT '',
  outbound        INTEGER NOT NULL DEFAULT 0,
  read            INTEGER NOT NULL DEFAULT 0,
  attachments     TEXT NOT NULL DEFAULT '[]',
  UNIQUE (account_id, external_id)
);
CREATE INDEX IF NOT EXISTS idx_msg_conv ON messages(conversation_id, sent_at);
CREATE INDEX IF NOT EXISTS idx_msg_unread ON messages(read, sent_at DESC);
CREATE INDEX IF NOT EXISTS idx_msg_conv_read ON messages(conversation_id, read);

-- Email HTML, apart from the messages it belongs to: it is most of the
-- database by size, and only the thread view and a few readers need it, so
-- keeping it out of `messages` keeps feed, thread and unread scans small.
-- `html` is TEXT, or a raw-deflate BLOB for anything longer than a snippet.
CREATE TABLE IF NOT EXISTS message_html (
  message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  html       NOT NULL
);

-- Search index, kept in sync by triggers so a message is findable the
-- instant it lands.
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
  subject, body, sender_name, sender_handle,
  content='messages', content_rowid='rowid', tokenize='porter unicode61'
);

CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, subject, body, sender_name, sender_handle)
  VALUES (new.rowid, new.subject, new.body, new.sender_name, new.sender_handle);
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, body, sender_name, sender_handle)
  VALUES ('delete', old.rowid, old.subject, old.body, old.sender_name, old.sender_handle);
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_au2 AFTER UPDATE OF subject, body, sender_name, sender_handle ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, body, sender_name, sender_handle)
  VALUES ('delete', old.rowid, old.subject, old.body, old.sender_name, old.sender_handle);
  INSERT INTO messages_fts(rowid, subject, body, sender_name, sender_handle)
  VALUES (new.rowid, new.subject, new.body, new.sender_name, new.sender_handle);
END;

-- Events that arrived encrypted and could not be read yet. Without this a
-- message stored as undecryptable stays that way forever, because the sync
-- cursor moves past it and nothing ever looks at it again.
CREATE TABLE IF NOT EXISTS pending_decryption (
  account_id  TEXT NOT NULL,
  external_id TEXT NOT NULL,
  room_id     TEXT NOT NULL,
  event_json  TEXT NOT NULL,
  PRIMARY KEY (account_id, external_id)
);

-- Relations (reactions, edits) that arrived before the message they point at,
-- kept until that message is stored (a gap fill can bring it later).
CREATE TABLE IF NOT EXISTS pending_relations (
  account_id  TEXT NOT NULL,
  external_id TEXT NOT NULL,
  target_id   TEXT NOT NULL,
  room_id     TEXT NOT NULL,
  event_json  TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  PRIMARY KEY (account_id, external_id)
);
CREATE INDEX IF NOT EXISTS idx_pending_relations_target ON pending_relations(account_id, target_id);

-- Per-connector sync cursors (IMAP UIDVALIDITY/UID, Matrix since token).
CREATE TABLE IF NOT EXISTS sync_state (
  account_id TEXT NOT NULL,
  key        TEXT NOT NULL,
  value      TEXT NOT NULL,
  PRIMARY KEY (account_id, key)
);

-- Agent send gate. Every message the agent wants to send lands here as
-- 'pending' and is only dispatched after a human approves it; the app
-- never lets the agent reach a connector's send directly.
CREATE TABLE IF NOT EXISTS outbox (
  id                       TEXT PRIMARY KEY,
  account_id               TEXT NOT NULL,
  conversation_id          TEXT NOT NULL,
  conversation_external_id TEXT NOT NULL,
  conversation_title       TEXT NOT NULL DEFAULT '',
  network                  TEXT,
  body                     TEXT NOT NULL,
  status                   TEXT NOT NULL DEFAULT 'pending',
  created_by               TEXT NOT NULL DEFAULT 'agent',
  created_at               INTEGER NOT NULL,
  approved_at              INTEGER,
  sent_at                  INTEGER,
  error                    TEXT
);
CREATE INDEX IF NOT EXISTS idx_outbox_status ON outbox(status, created_at DESC);

-- Append-only record of what the agent read and sent.
CREATE TABLE IF NOT EXISTS audit_log (
  id     INTEGER PRIMARY KEY AUTOINCREMENT,
  ts     INTEGER NOT NULL,
  actor  TEXT NOT NULL,
  action TEXT NOT NULL,
  detail TEXT
);

-- Change feed for device sync (see changes.rs). One row per changed entity; the
-- triggers that fill it are created only while sync is on.
CREATE TABLE IF NOT EXISTS change_log (
  seq       INTEGER PRIMARY KEY AUTOINCREMENT,
  kind      TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  deleted   INTEGER NOT NULL DEFAULT 0,
  UNIQUE (kind, entity_id)
);
