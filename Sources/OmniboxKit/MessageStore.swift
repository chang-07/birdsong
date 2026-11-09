import Foundation
import CryptoKit

/// Durable home for every message from every account, and the single place the
/// unified inbox is computed.
public final class MessageStore: @unchecked Sendable {
    let db: Database
    let lock = NSLock()

    /// Run `body` holding the store lock. Internal so outbox/audit methods in
    /// other files share the same serialization as the core queries.
    func withLock<T>(_ body: () throws -> T) rethrows -> T {
        lock.lock(); defer { lock.unlock() }
        return try body()
    }

    public init(path: String) throws {
        db = try Database(path: path)
        try db.execute(Self.schema)
        try? db.execute("ALTER TABLE outbox ADD COLUMN envelope TEXT")
        try? db.execute("ALTER TABLE messages ADD COLUMN html TEXT")
        try? db.execute("ALTER TABLE messages ADD COLUMN reactions TEXT")
    }

    public static func inMemory() throws -> MessageStore {
        try MessageStore(path: ":memory:")
    }

    static let schema = """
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
    CREATE TRIGGER IF NOT EXISTS messages_fts_au AFTER UPDATE ON messages BEGIN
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
    """

    // MARK: - Accounts

    public func upsert(account: Account) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run(
            """
            INSERT INTO accounts (id, kind, label, self_handle, color) VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, label = excluded.label,
              self_handle = excluded.self_handle, color = excluded.color
            """,
            [.text(account.id), .text(account.kind.rawValue), .text(account.label),
             .text(account.selfHandle), .text(account.colorHex)]
        )
    }

    // MARK: - Ingest

    /// Insert a message, creating its conversation if needed. Idempotent on
    /// (accountID, externalID) so a connector may replay a window of history
    /// after a reconnect without producing duplicates.
    ///
    /// Returns the conversation id when the message was new, otherwise nil.
    @discardableResult
    public func ingest(accountID: String, kind: AccountKind, message: IncomingMessage) throws -> String? {
        lock.lock(); defer { lock.unlock() }

        let conversationID = Self.identifier(accountID, message.threadKey)
        let messageID = Self.identifier(accountID, message.externalID)

        return try db.transaction {
            let existing = try db.query(
                "SELECT id FROM messages WHERE account_id = ? AND external_id = ?",
                [.text(accountID), .text(message.externalID)]
            )

            try db.run(
                """
                INSERT INTO conversations (id, account_id, kind, external_id, title, participants, last_activity)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(account_id, external_id) DO UPDATE SET
                  last_activity = MAX(conversations.last_activity, excluded.last_activity),
                  title = CASE WHEN conversations.title = '' THEN excluded.title ELSE conversations.title END
                """,
                [.text(conversationID), .text(accountID), .text(kind.rawValue), .text(message.threadKey),
                 .text(message.threadTitle), .text(Self.encode(message.participants)),
                 .int(message.sentAt.millis)]
            )

            guard existing.isEmpty else {
                if let html = message.html {
                    try db.run(
                        "UPDATE messages SET html = ?, body = ? WHERE account_id = ? AND external_id = ? AND html IS NULL",
                        [.text(html), .text(message.body), .text(accountID), .text(message.externalID)]
                    )
                }
                return nil
            }

            let attachments = (try? JSONEncoder().encode(message.attachments))
                .flatMap { String(data: $0, encoding: .utf8) } ?? "[]"

            try db.run(
                """
                INSERT INTO messages (id, conversation_id, account_id, external_id, sender_name,
                  sender_handle, sent_at, subject, body, outbound, read, attachments, html)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                [.text(messageID), .text(conversationID), .text(accountID), .text(message.externalID),
                 .text(message.senderName), .text(message.senderHandle), .int(message.sentAt.millis),
                 message.subject.map { SQLValue.text($0) } ?? .null, .text(message.body),
                 .int(message.outbound ? 1 : 0), .int(message.read || message.outbound ? 1 : 0),
                 .text(attachments), message.html.map { SQLValue.text($0) } ?? .null]
            )

            // New inbound traffic pulls a thread back out of the archive — the
            // behaviour every mail client on this platform has.
            if !message.outbound {
                try db.run("UPDATE conversations SET archived = 0 WHERE id = ?", [.text(conversationID)])
            }
            try mergeParticipants(conversationID: conversationID, incoming: message.participants)
            return conversationID
        }
    }

    private func mergeParticipants(conversationID: String, incoming: [String]) throws {
        let rows = try db.query("SELECT participants FROM conversations WHERE id = ?", [.text(conversationID)])
        guard let row = rows.first else { return }
        var merged = Set(Self.decode(row.string("participants")))
        merged.formUnion(incoming)
        try db.run("UPDATE conversations SET participants = ? WHERE id = ?",
                   [.text(Self.encode(merged.sorted())), .text(conversationID)])
    }

    // MARK: - Reads

    /// The unified feed: every conversation from every account in one list,
    /// newest activity first. This is the query the whole app exists to run.
    public func feed(_ query: FeedQuery = FeedQuery()) throws -> [FeedItem] {
        lock.lock(); defer { lock.unlock() }

        var clauses = [query.filter == .archived ? "c.archived = 1" : "c.archived = 0"]
        var params: [SQLValue] = []
        if query.filter == .unread { clauses.append("unread_count > 0") }
        if let accountID = query.accountID {
            clauses.append("c.account_id = ?")
            params.append(.text(accountID))
        }
        params.append(.int(Int64(query.limit)))

        let rows = try db.query(
            """
            SELECT c.*, a.label AS account_label, a.color AS account_color,
                   (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0) AS unread_count,
                   substr(l.body, 1, 600) AS preview, l.sender_name AS preview_sender, COALESCE(l.outbound, 0) AS last_outbound
            FROM conversations c
            JOIN accounts a ON a.id = c.account_id
            LEFT JOIN messages l ON l.rowid = (
              SELECT rowid FROM messages WHERE conversation_id = c.id ORDER BY sent_at DESC LIMIT 1
            )
            WHERE \(clauses.joined(separator: " AND "))
            ORDER BY c.last_activity DESC
            LIMIT ?
            """,
            params
        )

        return rows.map { row in
            FeedItem(
                conversation: Self.conversation(from: row),
                accountLabel: row.string("account_label"),
                accountColorHex: row.string("account_color"),
                preview: Self.oneLine(row.string("preview")),
                previewSender: row.string("preview_sender"),
                lastOutbound: row.bool("last_outbound")
            )
        }
    }

    public func conversation(id: String) throws -> (conversation: Conversation, messages: [Message])? {
        lock.lock(); defer { lock.unlock() }

        let rows = try db.query(
            """
            SELECT c.*, (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0) AS unread_count
            FROM conversations c WHERE c.id = ?
            """,
            [.text(id)]
        )
        guard let row = rows.first else { return nil }

        let messageRows = try db.query(
            "SELECT * FROM messages WHERE conversation_id = ? ORDER BY sent_at ASC", [.text(id)]
        )
        return (Self.conversation(from: row), messageRows.map(Self.message(from:)))
    }

    /// Full-text search across every account at once.
    public func search(_ text: String, limit: Int = 60) throws -> [SearchHit] {
        lock.lock(); defer { lock.unlock() }

        let match = Self.matchQuery(text)
        guard !match.isEmpty else { return [] }

        let rows = try db.query(
            """
            SELECT m.*, c.title AS conversation_title, a.label AS account_label, a.color AS account_color,
                   c.external_id AS conversation_external_id, c.kind AS conversation_kind
            FROM messages_fts f
            JOIN messages m ON m.rowid = f.rowid
            JOIN conversations c ON c.id = m.conversation_id
            JOIN accounts a ON a.id = m.account_id
            WHERE messages_fts MATCH ?
            ORDER BY bm25(messages_fts, 4.0, 1.0, 2.0, 2.0), m.sent_at DESC
            LIMIT ?
            """,
            [.text(match), .int(Int64(limit))]
        )

        return rows.map { row in
            SearchHit(
                message: Self.message(from: row),
                conversationTitle: row.string("conversation_title"),
                accountLabel: row.string("account_label"),
                accountColorHex: row.string("account_color"),
                conversationExternalID: row.string("conversation_external_id"),
                conversationKind: AccountKind(rawValue: row.string("conversation_kind")) ?? .email
            )
        }
    }

    public func counts() throws -> InboxCounts {
        lock.lock(); defer { lock.unlock() }

        let total = try db.query("SELECT COUNT(*) AS n FROM conversations WHERE archived = 0")
        let unread = try db.query(
            """
            SELECT COUNT(DISTINCT m.conversation_id) AS n FROM messages m
            JOIN conversations c ON c.id = m.conversation_id
            WHERE m.read = 0 AND c.archived = 0
            """
        )
        return InboxCounts(total: total.first?.int("n") ?? 0, unread: unread.first?.int("n") ?? 0)
    }

    public struct UnreadConversation: Sendable {
        public let id: String
        public let title: String
        public let kind: AccountKind
        public let unread: Int
    }

    public func unreadConversations(kind: AccountKind? = nil, externalIDs: [String]? = nil) throws -> [UnreadConversation] {
        lock.lock(); defer { lock.unlock() }
        var sql = """
            SELECT c.id, c.title, c.kind, COUNT(m.id) AS n FROM conversations c
            JOIN messages m ON m.conversation_id = c.id AND m.read = 0
            WHERE c.archived = 0
            """
        var params: [SQLValue] = []
        if let kind { sql += " AND c.kind = ?"; params.append(.text(kind.rawValue)) }
        if let externalIDs {
            guard !externalIDs.isEmpty else { return [] }
            let marks = Array(repeating: "?", count: externalIDs.count).joined(separator: ",")
            sql += " AND (c.external_id IN (\(marks)) OR c.id IN (\(marks)))"
            params += externalIDs.map { .text($0) } + externalIDs.map { .text($0) }
        }
        sql += " GROUP BY c.id ORDER BY c.last_activity DESC"
        return try db.query(sql, params).map {
            UnreadConversation(id: $0.string("id"), title: $0.string("title"),
                               kind: AccountKind(rawValue: $0.string("kind")) ?? .email, unread: $0.int("n"))
        }
    }

    // MARK: - Mutations

    public func markRead(conversationID: String, read: Bool) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run("UPDATE messages SET read = ? WHERE conversation_id = ?",
                   [.int(read ? 1 : 0), .text(conversationID)])
    }

    public func setArchived(conversationID: String, archived: Bool) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run("UPDATE conversations SET archived = ? WHERE id = ?",
                   [.int(archived ? 1 : 0), .text(conversationID)])
    }

    public func setMuted(conversationID: String, muted: Bool) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run("UPDATE conversations SET muted = ? WHERE id = ?",
                   [.int(muted ? 1 : 0), .text(conversationID)])
    }

    public func syncState(accountID: String, key: String) throws -> String? {
        lock.lock(); defer { lock.unlock() }
        let rows = try db.query("SELECT value FROM sync_state WHERE account_id = ? AND key = ?",
                                [.text(accountID), .text(key)])
        return rows.first?.string("value")
    }

    public func setSyncState(accountID: String, key: String, value: String) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run(
            """
            INSERT INTO sync_state (account_id, key, value) VALUES (?, ?, ?)
            ON CONFLICT(account_id, key) DO UPDATE SET value = excluded.value
            """,
            [.text(accountID), .text(key), .text(value)]
        )
    }

    /// Replace a message body in place — Matrix edits (m.replace) arrive as
    /// new events pointing at an older one. Returns the conversation that
    /// changed, or nil when the original was never seen.
    @discardableResult
    public func amendMessage(accountID: String, externalID: String, body: String) throws -> String? {
        lock.lock(); defer { lock.unlock() }
        let rows = try db.query(
            "SELECT conversation_id, body FROM messages WHERE account_id = ? AND external_id = ?",
            [.text(accountID), .text(externalID)]
        )
        guard let row = rows.first, row.string("body") != body else { return nil }
        try db.run(
            "UPDATE messages SET body = ? WHERE account_id = ? AND external_id = ?",
            [.text(body), .text(accountID), .text(externalID)]
        )
        return row.string("conversation_id")
    }

    public func setReactions(accountID: String, externalID: String, reactions: [String]) throws -> String? {
        lock.lock(); defer { lock.unlock() }
        let rows = try db.query(
            "SELECT conversation_id, reactions FROM messages WHERE account_id = ? AND external_id = ?",
            [.text(accountID), .text(externalID)]
        )
        guard let row = rows.first else { return nil }
        let encoded = reactions.isEmpty ? nil : String(decoding: try JSONEncoder().encode(reactions), as: UTF8.self)
        guard row.optionalString("reactions") != encoded else { return nil }
        try db.run(
            "UPDATE messages SET reactions = ? WHERE account_id = ? AND external_id = ?",
            [encoded.map { SQLValue.text($0) } ?? .null, .text(accountID), .text(externalID)]
        )
        return row.string("conversation_id")
    }

    /// Delete a message outright, for a redaction.
    @discardableResult
    public func removeMessage(accountID: String, externalID: String) throws -> String? {
        lock.lock(); defer { lock.unlock() }
        let rows = try db.query(
            "SELECT conversation_id FROM messages WHERE account_id = ? AND external_id = ?",
            [.text(accountID), .text(externalID)]
        )
        guard let row = rows.first else { return nil }
        try db.run(
            "DELETE FROM messages WHERE account_id = ? AND external_id = ?",
            [.text(accountID), .text(externalID)]
        )
        return row.string("conversation_id")
    }

    /// Rename a conversation, for a room whose name or membership changed.
    public func renameConversation(accountID: String, externalID: String, title: String) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run(
            "UPDATE conversations SET title = ? WHERE account_id = ? AND external_id = ?",
            [.text(title), .text(accountID), .text(externalID)]
        )
    }

    /// Conversations whose title may not reflect the room's real name: empty,
    /// still the raw room id, a bare bridge-ghost localpart, or an auto-built
    /// member list (which must yield to an explicit m.room.name when one
    /// exists). Returns (externalID, currentTitle) so the caller can tell an
    /// authoritative rename from a no-op.
    public func conversationsNeedingTitle(
        accountID: String, limit: Int = 40
    ) throws -> [(externalID: String, title: String)] {
        lock.lock(); defer { lock.unlock() }
        let rows = try db.query(
            """
            SELECT external_id, title FROM conversations
            WHERE account_id = ? AND kind = 'matrix'
              AND (title = '' OR title = external_id OR title LIKE '!%:%'
                   OR title LIKE 'discordgo\\_%' ESCAPE '\\'
                   OR title LIKE 'instagramgo\\_%' ESCAPE '\\'
                   OR title LIKE '% and %')
            LIMIT ?
            """,
            [.text(accountID), .int(Int64(limit))]
        )
        return rows.map { ($0.string("external_id"), $0.string("title")) }
    }

    // MARK: - Deferred decryption

    public func rememberUndecrypted(
        accountID: String, externalID: String, roomID: String, eventJSON: String
    ) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run(
            """
            INSERT INTO pending_decryption (account_id, external_id, room_id, event_json)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(account_id, external_id) DO UPDATE SET event_json = excluded.event_json
            """,
            [.text(accountID), .text(externalID), .text(roomID), .text(eventJSON)]
        )
    }

    public func pendingDecryption(accountID: String, limit: Int = 2000)
        throws -> [(externalID: String, roomID: String, eventJSON: String)] {
        lock.lock(); defer { lock.unlock() }
        let rows = try db.query(
            "SELECT external_id, room_id, event_json FROM pending_decryption WHERE account_id = ? LIMIT ?",
            [.text(accountID), .int(Int64(limit))]
        )
        return rows.map {
            ($0.string("external_id"), $0.string("room_id"), $0.string("event_json"))
        }
    }

    public func clearPendingDecryption(accountID: String, externalID: String) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run(
            "DELETE FROM pending_decryption WHERE account_id = ? AND external_id = ?",
            [.text(accountID), .text(externalID)]
        )
    }

    /// Rewrite the display name on everything a sender has already sent —
    /// for when the name arrives after the messages did, as it does for
    /// bridge ghost users whose member events never carry one.
    public func updateSenderName(accountID: String, handle: String, name: String) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run(
            "UPDATE messages SET sender_name = ? WHERE account_id = ? AND sender_handle = ? AND sender_name != ?",
            [.text(name), .text(accountID), .text(handle), .text(name)]
        )
    }

    /// Drop every message from an account, keeping the account itself.
    /// Used when history has to be re-fetched — for instance after room keys
    /// arrive and the stored copies are all unreadable placeholders.
    public func deleteMessages(accountID: String) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run("DELETE FROM messages WHERE account_id = ?", [.text(accountID)])
        try db.run("DELETE FROM conversations WHERE account_id = ?", [.text(accountID)])
        try db.run("DELETE FROM pending_decryption WHERE account_id = ?", [.text(accountID)])
    }

    public func pendingDecryptionCount(accountID: String) throws -> Int {
        lock.lock(); defer { lock.unlock() }
        let rows = try db.query(
            "SELECT COUNT(*) AS n FROM pending_decryption WHERE account_id = ?", [.text(accountID)]
        )
        return rows.first?.int("n") ?? 0
    }

    /// Remove an account and, through the foreign-key cascade, every
    /// conversation and message that came from it.
    public func deleteAccount(id: String) throws {
        lock.lock(); defer { lock.unlock() }
        try db.run("DELETE FROM sync_state WHERE account_id = ?", [.text(id)])
        try db.run("DELETE FROM accounts WHERE id = ?", [.text(id)])
    }

    /// Test seam: lets a test delete rows and assert the FTS triggers followed.
    public func executeRaw(_ sql: String) throws {
        lock.lock(); defer { lock.unlock() }
        try db.execute(sql)
    }

    // MARK: - Mapping

    private static func conversation(from row: Row) -> Conversation {
        Conversation(
            id: row.string("id"),
            accountID: row.string("account_id"),
            kind: AccountKind(rawValue: row.string("kind")) ?? .email,
            externalID: row.string("external_id"),
            title: row.string("title"),
            participants: decode(row.string("participants")),
            lastActivity: row.date("last_activity"),
            unreadCount: row.int("unread_count"),
            archived: row.bool("archived"),
            muted: row.bool("muted")
        )
    }

    private static func message(from row: Row) -> Message {
        let attachments = (row.string("attachments").data(using: .utf8))
            .flatMap { try? JSONDecoder().decode([Attachment].self, from: $0) } ?? []
        return Message(
            id: row.string("id"),
            conversationID: row.string("conversation_id"),
            accountID: row.string("account_id"),
            externalID: row.string("external_id"),
            senderName: row.string("sender_name"),
            senderHandle: row.string("sender_handle"),
            sentAt: row.date("sent_at"),
            subject: row.optionalString("subject"),
            body: row.string("body"),
            outbound: row.bool("outbound"),
            read: row.bool("read"),
            attachments: attachments,
            html: row.optionalString("html"),
            reactions: row.optionalString("reactions").flatMap { $0.data(using: .utf8) }
                .flatMap { try? JSONDecoder().decode([String].self, from: $0) } ?? []
        )
    }

    static func identifier(_ parts: String...) -> String {
        let digest = Insecure.SHA1.hash(data: Data(parts.joined(separator: " ").utf8))
        return digest.map { String(format: "%02x", $0) }.joined().prefix(24).description
    }

    private static func encode(_ values: [String]) -> String {
        (try? JSONEncoder().encode(values)).flatMap { String(data: $0, encoding: .utf8) } ?? "[]"
    }

    private static func decode(_ json: String) -> [String] {
        (json.data(using: .utf8)).flatMap { try? JSONDecoder().decode([String].self, from: $0) } ?? []
    }

    private static func oneLine(_ text: String) -> String {
        let collapsed = text.prefix(600).split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return String(collapsed.prefix(220))
    }

    /// Turn user input into an FTS5 MATCH expression. Every term is quoted so
    /// that a stray `"`, `*` or `NEAR` from the search field can never become
    /// syntax. The final term gets a prefix `*` so results narrow while the
    /// user is still typing — `inv` already finds `invoice`.
    static func matchQuery(_ raw: String) -> String {
        let terms = raw.lowercased()
            .split(whereSeparator: { !($0.isLetter || $0.isNumber || "@._-".contains($0)) })
            .map { "\"\($0.replacingOccurrences(of: "\"", with: "\"\""))\"" }
        guard var last = terms.last else { return "" }
        last += "*"
        return (terms.dropLast() + [last]).joined(separator: " AND ")
    }
}
