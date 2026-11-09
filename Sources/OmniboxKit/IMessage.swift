import Foundation
import SQLite3
import AppKit

public struct IMessageChat: Sendable, Hashable {
    public let guid: String
    public let identifier: String
    public let title: String
    public let service: String
    public let participants: [String]
    public let lastActivity: Date
    public let unread: Int
}

public struct IMessageItem: Sendable, Hashable {
    public let rowID: Int
    public let guid: String
    public let chatGUID: String
    public let sender: String
    public let senderName: String
    public let date: Date
    public let text: String
    public let fromMe: Bool
    public let read: Bool
    public let attachments: [Attachment]
}

public final class IMessageReader: @unchecked Sendable {
    public static var defaultPath: String { NSHomeDirectory() + "/Library/Messages/chat.db" }

    public static var hasAccess: Bool {
        guard let handle = FileHandle(forReadingAtPath: defaultPath) else { return false }
        try? handle.close()
        return true
    }

    private let path: String
    private let lock = NSLock()
    private var contacts: [String: String]?
    private var photos: [String: Data] = [:]

    public init(path: String = IMessageReader.defaultPath, contacts: [String: String]? = nil) {
        self.path = path
        self.contacts = contacts
    }

    private func withDB<T>(_ body: (OpaquePointer) throws -> T) throws -> T {
        var db: OpaquePointer?
        let flags = SQLITE_OPEN_READONLY | SQLITE_OPEN_NOMUTEX
        guard sqlite3_open_v2("file:\(path)?mode=ro", &db, flags | SQLITE_OPEN_URI, nil) == SQLITE_OK, let db else {
            let msg = db.map { String(cString: sqlite3_errmsg($0)) } ?? "cannot open"
            sqlite3_close_v2(db)
            throw ConnectorError("cannot read Messages database (\(msg)); grant Full Disk Access")
        }
        defer { sqlite3_close_v2(db) }
        sqlite3_busy_timeout(db, 3_000)
        return try body(db)
    }

    private func rows(_ db: OpaquePointer, _ sql: String, _ bind: [Any] = [], _ each: (OpaquePointer) -> Void) throws {
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else {
            throw ConnectorError("messages query failed: \(String(cString: sqlite3_errmsg(db)))")
        }
        defer { sqlite3_finalize(stmt) }
        let transient = unsafeBitCast(-1, to: sqlite3_destructor_type.self)
        for (i, v) in bind.enumerated() {
            if let s = v as? String { sqlite3_bind_text(stmt, Int32(i + 1), s, -1, transient) }
            else if let n = v as? Int { sqlite3_bind_int64(stmt, Int32(i + 1), Int64(n)) }
        }
        while sqlite3_step(stmt) == SQLITE_ROW { each(stmt) }
    }

    private static func text(_ s: OpaquePointer, _ i: Int32) -> String {
        sqlite3_column_text(s, i).map { String(cString: $0) } ?? ""
    }

    private static func blob(_ s: OpaquePointer, _ i: Int32) -> Data? {
        guard let p = sqlite3_column_blob(s, i) else { return nil }
        return Data(bytes: p, count: Int(sqlite3_column_bytes(s, i)))
    }

    static func appleDate(_ raw: Int64) -> Date {
        let seconds = raw > 1_000_000_000_000 ? Double(raw) / 1_000_000_000 : Double(raw)
        return Date(timeIntervalSinceReferenceDate: seconds)
    }

    public func chats(limit: Int = 40) throws -> [IMessageChat] {
        let names = contactNames()
        return try withDB { db in
            var out: [IMessageChat] = []
            let sql = """
            SELECT c.ROWID, c.guid, c.chat_identifier, IFNULL(c.display_name,''), IFNULL(c.service_name,''),
                   MAX(m.date), SUM(CASE WHEN m.is_read = 0 AND m.is_from_me = 0 THEN 1 ELSE 0 END)
            FROM chat c
            JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID
            JOIN message m ON m.ROWID = cmj.message_id
            GROUP BY c.ROWID ORDER BY MAX(m.date) DESC LIMIT ?
            """
            var raw: [(Int, String, String, String, String, Int64, Int)] = []
            try rows(db, sql, [limit]) { s in
                raw.append((Int(sqlite3_column_int64(s, 0)), Self.text(s, 1), Self.text(s, 2), Self.text(s, 3),
                            Self.text(s, 4), sqlite3_column_int64(s, 5), Int(sqlite3_column_int64(s, 6))))
            }
            for r in raw {
                var handles: [String] = []
                try rows(db, "SELECT h.id FROM chat_handle_join chj JOIN handle h ON h.ROWID = chj.handle_id WHERE chj.chat_id = ?", [r.0]) {
                    handles.append(Self.text($0, 0))
                }
                let title = !r.3.isEmpty ? r.3
                    : handles.isEmpty ? Self.name(for: r.2, in: names)
                    : handles.map { Self.name(for: $0, in: names) }.joined(separator: ", ")
                out.append(IMessageChat(guid: r.1, identifier: r.2, title: title, service: r.4,
                                        participants: handles, lastActivity: Self.appleDate(r.5), unread: r.6))
            }
            return out
        }
    }

    public struct Tapback: Sendable {
        public let rowID: Int
        public let target: String
        public let type: Int
        public let emoji: String
        public let actor: String
    }

    public static func tapbackEmoji(type: Int, custom: String) -> String? {
        switch type % 1000 {
        case 0: return "❤️"
        case 1: return "👍"
        case 2: return "👎"
        case 3: return "😂"
        case 4: return "‼️"
        case 5: return "❓"
        case 6: return custom.isEmpty ? nil : custom
        default: return nil
        }
    }

    public func tapbacks(chatGUID: String, afterRowID: Int) throws -> [Tapback] {
        try withDB { db in
            var out: [Tapback] = []
            let sql = """
            SELECT m.ROWID, IFNULL(m.associated_message_guid,''), m.associated_message_type,
                   IFNULL(m.associated_message_emoji,''), m.is_from_me, IFNULL(h.id,'')
            FROM chat c
            JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID
            JOIN message m ON m.ROWID = cmj.message_id
            LEFT JOIN handle h ON h.ROWID = m.handle_id
            WHERE c.guid = ? AND m.ROWID > ? AND m.associated_message_type BETWEEN 2000 AND 3999
            ORDER BY m.ROWID ASC
            """
            try rows(db, sql, [chatGUID, afterRowID]) { s in
                let raw = Self.text(s, 1)
                let target = raw.split(separator: "/").last.map(String.init) ?? raw
                out.append(Tapback(rowID: Int(sqlite3_column_int64(s, 0)), target: target,
                                   type: Int(sqlite3_column_int(s, 2)), emoji: Self.text(s, 3),
                                   actor: sqlite3_column_int(s, 4) != 0 ? "me" : Self.text(s, 5)))
            }
            return out
        }
    }

    public func messages(chatGUID: String, limit: Int = 30, afterRowID: Int = 0) throws -> [IMessageItem] {
        let names = contactNames()
        return try withDB { db in
            var out: [IMessageItem] = []
            let sql = """
            SELECT m.ROWID, m.guid, IFNULL(m.text,''), m.attributedBody, m.date, m.is_from_me, m.is_read,
                   IFNULL(h.id,''), m.cache_has_attachments
            FROM chat c
            JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID
            JOIN message m ON m.ROWID = cmj.message_id
            LEFT JOIN handle h ON h.ROWID = m.handle_id
            WHERE c.guid = ? AND m.ROWID > ? AND m.associated_message_type = 0
            ORDER BY m.date DESC LIMIT ?
            """
            var pending: [(Int, String, String, Data?, Int64, Bool, Bool, String, Bool)] = []
            try rows(db, sql, [chatGUID, afterRowID, limit]) { s in
                pending.append((Int(sqlite3_column_int64(s, 0)), Self.text(s, 1), Self.text(s, 2), Self.blob(s, 3),
                                sqlite3_column_int64(s, 4), sqlite3_column_int(s, 5) != 0, sqlite3_column_int(s, 6) != 0,
                                Self.text(s, 7), sqlite3_column_int(s, 8) != 0))
            }
            for p in pending.reversed() {
                var files: [Attachment] = []
                if p.8 {
                    try rows(db, """
                        SELECT IFNULL(a.transfer_name, a.filename), IFNULL(a.mime_type,''), a.total_bytes, IFNULL(a.filename,'')
                        FROM message_attachment_join maj JOIN attachment a ON a.ROWID = maj.attachment_id
                        WHERE maj.message_id = ?
                        """, [p.0]) { s in
                        let local = Self.text(s, 3).replacingOccurrences(of: "~", with: NSHomeDirectory(), options: .anchored)
                        files.append(Attachment(filename: Self.text(s, 0), mimeType: Self.text(s, 1),
                                                size: Int(sqlite3_column_int64(s, 2)),
                                                url: local.isEmpty ? nil : URL(fileURLWithPath: local).absoluteString))
                    }
                }
                var body = p.2.isEmpty ? (p.3.flatMap(Self.decodeAttributedBody) ?? "") : p.2
                body = body.replacingOccurrences(of: "\u{FFFC}", with: "").trimmingCharacters(in: .whitespacesAndNewlines)
                if body.isEmpty && files.isEmpty { continue }
                out.append(IMessageItem(rowID: p.0, guid: p.1, chatGUID: chatGUID,
                                        sender: p.5 ? "me" : p.7, senderName: p.5 ? "me" : Self.name(for: p.7, in: names),
                                        date: Self.appleDate(p.4), text: body, fromMe: p.5, read: p.6 || p.5,
                                        attachments: files))
            }
            return out
        }
    }

    public func search(_ query: String, limit: Int = 20) throws -> [IMessageItem] {
        let terms = query.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
        guard let key = terms.max(by: { $0.count < $1.count }) else { return [] }
        let names = contactNames()
        let whole = ChatMatcher.normalize(query)
        return try withDB { db in
            var senders: [String] = []
            try rows(db, "SELECT id FROM handle") { s in
                let h = Self.text(s, 0)
                let n = ChatMatcher.normalize(Self.name(for: h, in: names))
                if n.contains(whole) || h.lowercased().contains(query.lowercased()) { senders.append(h) }
            }
            let capital = key.prefix(1).uppercased() + key.dropFirst()
            let marks = senders.isEmpty ? "" : " OR h.id IN (\(Array(repeating: "?", count: senders.count).joined(separator: ",")))"
            let sql = """
            SELECT m.ROWID, m.guid, IFNULL(m.text,''), m.attributedBody, m.date, m.is_from_me, m.is_read,
                   IFNULL(h.id,''), c.guid
            FROM message m
            JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
            JOIN chat c ON c.ROWID = cmj.chat_id
            LEFT JOIN handle h ON h.ROWID = m.handle_id
            WHERE m.associated_message_type = 0 AND (m.text LIKE ? OR instr(m.attributedBody, CAST(? AS BLOB)) > 0
                  OR instr(m.attributedBody, CAST(? AS BLOB)) > 0 OR instr(m.attributedBody, CAST(? AS BLOB)) > 0\(marks))
            ORDER BY m.date DESC LIMIT ?
            """
            var out: [IMessageItem] = []
            let bind: [Any] = ["%\(key)%", key, capital, key.uppercased()] + senders + [limit * 5]
            try rows(db, sql, bind) { s in
                let handle = Self.text(s, 7)
                let fromMe = sqlite3_column_int(s, 5) != 0
                var body = Self.text(s, 2)
                if body.isEmpty, let blob = Self.blob(s, 3) { body = Self.decodeAttributedBody(blob) ?? "" }
                body = body.replacingOccurrences(of: "\u{FFFC}", with: "").trimmingCharacters(in: .whitespacesAndNewlines)
                let lower = body.lowercased()
                let textHit = terms.allSatisfy { lower.contains($0) }
                guard textHit || (!fromMe && senders.contains(handle)), !body.isEmpty else { return }
                out.append(IMessageItem(rowID: Int(sqlite3_column_int64(s, 0)), guid: Self.text(s, 1), chatGUID: Self.text(s, 8),
                                        sender: fromMe ? "me" : handle, senderName: fromMe ? "me" : Self.name(for: handle, in: names),
                                        date: Self.appleDate(sqlite3_column_int64(s, 4)), text: body, fromMe: fromMe,
                                        read: sqlite3_column_int(s, 6) != 0 || fromMe, attachments: []))
            }
            return Array(out.prefix(limit))
        }
    }

    public func photo(for handle: String) -> Data? {
        _ = contactNames()
        lock.lock(); defer { lock.unlock() }
        return photos[Self.normalize(handle)]
    }

    public func chat(guid: String) throws -> IMessageChat? {
        try chats(limit: 2000).first { $0.guid == guid }
    }

    static func decodeAttributedBody(_ data: Data) -> String? {
        let bytes = [UInt8](data)
        let marker = Array("NSString".utf8)
        guard let start = (0...(max(0, bytes.count - marker.count))).first(where: {
            Array(bytes[$0..<min(bytes.count, $0 + marker.count)]) == marker
        }) else { return nil }
        var i = start + marker.count
        while i < bytes.count, bytes[i] != 0x2B { i += 1 }
        i += 1
        guard i < bytes.count else { return nil }
        var length = Int(bytes[i]); i += 1
        if length == 0x81 {
            guard i + 2 <= bytes.count else { return nil }
            length = Int(bytes[i]) | Int(bytes[i + 1]) << 8; i += 2
        } else if length == 0x82 {
            guard i + 4 <= bytes.count else { return nil }
            length = Int(bytes[i]) | Int(bytes[i + 1]) << 8 | Int(bytes[i + 2]) << 16 | Int(bytes[i + 3]) << 24; i += 4
        }
        guard length > 0, i + length <= bytes.count else { return nil }
        return String(decoding: bytes[i..<(i + length)], as: UTF8.self)
    }

    static func normalize(_ handle: String) -> String {
        if handle.contains("@") { return handle.lowercased() }
        let digits = handle.filter(\.isNumber)
        return String(digits.suffix(10))
    }

    static func name(for handle: String, in names: [String: String]) -> String {
        names[normalize(handle)] ?? handle
    }

    func contactNames() -> [String: String] {
        lock.lock(); defer { lock.unlock() }
        if let contacts { return contacts }
        var map: [String: String] = [:]
        let root = NSHomeDirectory() + "/Library/Application Support/AddressBook/Sources"
        let dirs = (try? FileManager.default.contentsOfDirectory(atPath: root)) ?? []
        for dir in dirs {
            let file = "\(root)/\(dir)/AddressBook-v22.abcddb"
            var db: OpaquePointer?
            guard sqlite3_open_v2("file:\(file)?mode=ro", &db, SQLITE_OPEN_READONLY | SQLITE_OPEN_URI, nil) == SQLITE_OK,
                  let db else { sqlite3_close_v2(db); continue }
            defer { sqlite3_close_v2(db) }
            let queries = [
                "SELECT IFNULL(r.ZFIRSTNAME,''), IFNULL(r.ZLASTNAME,''), IFNULL(r.ZORGANIZATION,''), p.ZFULLNUMBER, r.ZTHUMBNAILIMAGEDATA FROM ZABCDPHONENUMBER p JOIN ZABCDRECORD r ON r.Z_PK = p.ZOWNER",
                "SELECT IFNULL(r.ZFIRSTNAME,''), IFNULL(r.ZLASTNAME,''), IFNULL(r.ZORGANIZATION,''), e.ZADDRESS, r.ZTHUMBNAILIMAGEDATA FROM ZABCDEMAILADDRESS e JOIN ZABCDRECORD r ON r.Z_PK = e.ZOWNER",
            ]
            for q in queries {
                try? rows(db, q) { s in
                    let full = [Self.text(s, 0), Self.text(s, 1)].filter { !$0.isEmpty }.joined(separator: " ")
                    let name = full.isEmpty ? Self.text(s, 2) : full
                    let key = Self.normalize(Self.text(s, 3))
                    if !name.isEmpty, !key.isEmpty, map[key] == nil { map[key] = name }
                    if !key.isEmpty, photos[key] == nil, var img = Self.blob(s, 4), img.count > 64 {
                        if img.first == 0x01 { img.removeFirst() }
                        photos[key] = img
                    }
                }
            }
        }
        contacts = map
        return map
    }
}

public enum IMessageSender {
    public static func send(text: String, toChatGUID guid: String) async throws {
        let running = await MainActor.run {
            !NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.MobileSMS").isEmpty
        }
        guard running else { throw ConnectorError("Messages is not running; open it, then approve again") }
        let script = """
        on run argv
            tell application "Messages" to send (item 1 of argv) to chat id (item 2 of argv)
        end run
        """
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
        p.arguments = ["-e", script, text, guid]
        let err = Pipe()
        p.standardError = err
        p.standardOutput = FileHandle.nullDevice
        try p.run()
        p.waitUntilExit()
        guard p.terminationStatus == 0 else {
            let detail = String(decoding: err.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            throw ConnectorError("Messages refused the send: \(detail.trimmingCharacters(in: .whitespacesAndNewlines))")
        }
    }
}

public actor IMessageConnector: Connector {
    public nonisolated let account: Account
    private let reader: IMessageReader
    private let pollInterval: TimeInterval
    private let backfillChats: Int
    private var context: ConnectorContext?
    private var task: Task<Void, Never>?
    private var lastRowID: [String: Int] = [:]
    private var lastTapback: [String: Int] = [:]
    private var reactionState: [String: [String: [String: String]]] = [:]

    public init(account: Account, reader: IMessageReader = IMessageReader(),
                pollInterval: TimeInterval = 5, backfillChats: Int = 60) {
        self.account = account
        self.reader = reader
        self.pollInterval = pollInterval
        self.backfillChats = backfillChats
    }

    public func start(_ context: ConnectorContext) async {
        self.context = context
        context.status(.connecting)
        do {
            try sync(perChat: 40)
            context.status(.live)
        } catch {
            context.status(.error, error.localizedDescription)
            return
        }
        task = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(self?.pollInterval ?? 5))
                if Task.isCancelled { return }
                try? await self?.sync(perChat: 20)
            }
        }
    }

    public func stop() async {
        task?.cancel()
        task = nil
    }

    private func sync(perChat: Int) throws {
        var avatars: [(String, Data)] = []
        for chat in try reader.chats(limit: backfillChats) {
            for h in chat.participants { if let d = reader.photo(for: h) { avatars.append((h, d)) } }
            if chat.participants.count == 1, let d = reader.photo(for: chat.participants[0]) { avatars.append((chat.guid, d)) }
            let after = lastRowID[chat.guid] ?? 0
            let items = try reader.messages(chatGUID: chat.guid, limit: perChat, afterRowID: after)
            for m in items {
                context?.deliver(IncomingMessage(
                    externalID: m.guid, threadKey: chat.guid, threadTitle: "iMessage · \(chat.title)",
                    participants: chat.participants + [account.selfHandle],
                    senderName: m.senderName, senderHandle: m.fromMe ? account.selfHandle : m.sender,
                    sentAt: m.date, body: m.text, outbound: m.fromMe, read: m.read, attachments: m.attachments
                ))
            }
            if let last = items.last { lastRowID[chat.guid] = max(after, last.rowID) }
            applyTapbacks(chatGUID: chat.guid)
        }
        let batch = avatars
        Task { @MainActor in
            for (h, d) in batch { AvatarDirectory.shared.register(handle: h, imageData: d) }
        }
    }

    private func applyTapbacks(chatGUID: String) {
        guard let events = try? reader.tapbacks(chatGUID: chatGUID, afterRowID: lastTapback[chatGUID] ?? 0),
              !events.isEmpty else { return }
        var state = reactionState[chatGUID] ?? [:]
        var touched = Set<String>()
        for e in events {
            let slot = "\(e.actor)#\(e.type % 1000)"
            if e.type < 3000, let emoji = IMessageReader.tapbackEmoji(type: e.type, custom: e.emoji) {
                state[e.target, default: [:]][slot] = emoji
            } else {
                state[e.target]?[slot] = nil
            }
            touched.insert(e.target)
        }
        reactionState[chatGUID] = state
        lastTapback[chatGUID] = events.last?.rowID
        for target in touched {
            let emojis = (state[target] ?? [:]).sorted { $0.key < $1.key }.map(\.value)
            context?.react(externalID: target, reactions: emojis)
        }
    }

    public func send(to conversation: Conversation, body: String) async throws {
        try await IMessageSender.send(text: body, toChatGUID: conversation.externalID)
        Task {
            for delay in [0.3, 1.0, 2.5] {
                try? await Task.sleep(for: .seconds(delay))
                try? self.sync(perChat: 20)
            }
        }
    }
}
