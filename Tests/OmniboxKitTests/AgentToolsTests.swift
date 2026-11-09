import Testing
import Foundation
import SQLite3
@testable import OmniboxKit

@Suite("Agent tool args")
struct ToolArgsTests {
    @Test("Numbers arrive as ints, doubles or strings")
    func ints() {
        #expect(ToolArgs(["limit": 12]).int("limit") == 12)
        #expect(ToolArgs(["limit": 12.0]).int("limit") == 12)
        #expect(ToolArgs(["limit": " 12 "]).int("limit") == 12)
        #expect(ToolArgs(["limit": NSNumber(value: 7)]).int("limit") == 7)
        #expect(ToolArgs(["limit": "lots"]).int("limit") == nil)
        #expect(ToolArgs(["limit": 500]).int("limit", default: 20, range: 1...50) == 50)
        #expect(ToolArgs(["limit": 0]).int("limit", default: 20, range: 1...50) == 1)
        #expect(ToolArgs([:]).int("limit", default: 20, range: 1...50) == 20)
    }

    @Test("Booleans arrive as bools, numbers or words")
    func bools() {
        #expect(ToolArgs(["all": true]).bool("all"))
        #expect(ToolArgs(["all": "yes"]).bool("all"))
        #expect(ToolArgs(["all": 1]).bool("all"))
        #expect(!ToolArgs(["all": "false"]).bool("all"))
        #expect(ToolArgs(["unread": true]).bool("unread_only", "unread"))
        #expect(!ToolArgs([:]).bool("all"))
    }

    @Test("Strings take aliases and skip blanks")
    func strings() {
        #expect(ToolArgs(["chat_id": "abc"]).string("chat", "chat_id") == "abc")
        #expect(ToolArgs(["chat": "  ", "chat_id": "abc"]).string("chat", "chat_id") == "abc")
        #expect(ToolArgs(["uid": 42]).string("uid") == "42")
        #expect(ToolArgs(["chat": NSNull()]).string("chat") == nil)
    }

    @Test("Lists accept arrays or comma strings")
    func lists() {
        #expect(ToolArgs(["to": ["a@x.com", " b@x.com "]]).list("to") == ["a@x.com", "b@x.com"])
        #expect(ToolArgs(["to": "a@x.com, b@x.com;c@x.com"]).list("to") == ["a@x.com", "b@x.com", "c@x.com"])
        #expect(ToolArgs(["chats": "Ann, Ben"]).list("chats", split: false) == ["Ann, Ben"])
        #expect(ToolArgs([:]).list("to").isEmpty)
    }
}

@Suite("Chat matching")
struct ChatMatcherTests {
    let now = Date(timeIntervalSince1970: 1_000_000)

    func chats() -> [ChatCandidate] {
        [
            ChatCandidate(id: "c1", title: "Jordan Pike", network: "WhatsApp", lastActivity: now),
            ChatCandidate(id: "c2", title: "Jordan & Sam trip", network: "Instagram", lastActivity: now - 100),
            ChatCandidate(id: "c3", title: "Renée Okafor", network: "iMessage", lastActivity: now - 200, aliases: ["+15550100"]),
            ChatCandidate(id: "c4", title: "Book Club", network: "Messenger", lastActivity: now - 300),
            ChatCandidate(id: "c5", title: "Mom", network: "iMessage", lastActivity: now - 400),
            ChatCandidate(id: "c6", title: "Mom & Dad", network: "WhatsApp", lastActivity: now - 50),
        ]
    }

    @Test("Scores favour exact, then prefix, then contains, then typos")
    func scoring() {
        #expect(ChatMatcher.score("book club", "Book Club") == 100)
        #expect(ChatMatcher.score("jordan", "Jordan Pike") == 85)
        #expect(ChatMatcher.score("pike", "Jordan Pike") == 75)
        #expect(ChatMatcher.score("renee", "Renée Okafor") == 85)
        #expect(ChatMatcher.score("jor pi", "Jordan Pike") == 55)
        #expect(ChatMatcher.score("jordna", "Jordan Pike") == 40)
        #expect(ChatMatcher.score("zebra", "Jordan Pike") == 0)
    }

    @Test("Ids match before names")
    func idWins() {
        #expect(ChatMatcher.resolve("c4", in: chats(), strict: true) == .found(chats()[3], others: []))
    }

    @Test("Loose lookup picks the best match and lists the rest")
    func loose() {
        guard case .found(let c, let others) = ChatMatcher.resolve("jordan", in: chats(), strict: false) else {
            Issue.record("expected a match"); return
        }
        #expect(c.id == "c1")
        #expect(others.map(\.id) == ["c2"])
    }

    @Test("Strict lookup refuses to guess between chats")
    func strict() {
        guard case .ambiguous(let list) = ChatMatcher.resolve("jordan", in: chats(), strict: true) else {
            Issue.record("expected ambiguity"); return
        }
        #expect(Set(list.map(\.id)) == ["c1", "c2"])
        guard case .found(let mom, _) = ChatMatcher.resolve("mom", in: chats(), strict: true) else {
            Issue.record("exact title should win"); return
        }
        #expect(mom.id == "c5")
    }

    @Test("Aliases such as phone numbers match")
    func aliases() {
        guard case .found(let c, _) = ChatMatcher.resolve("+1 555 0100", in: chats(), strict: true) else {
            Issue.record("expected alias match"); return
        }
        #expect(c.id == "c3")
    }

    @Test("No match suggests the closest chats")
    func closest() {
        guard case .found(let typo, _) = ChatMatcher.resolve("bok clb", in: chats(), strict: false) else {
            Issue.record("typos should still match"); return
        }
        #expect(typo.id == "c4")
        guard case .none(let near) = ChatMatcher.resolve("bookclub", in: chats(), strict: false) else {
            Issue.record("expected no match"); return
        }
        #expect(near.first?.id == "c4")
    }
}

@Suite("Agent formatting")
struct AgentFormatTests {
    var cal: Calendar {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "UTC")!
        return c
    }

    @Test("Dates read relative to now")
    func when() {
        let now = Date(timeIntervalSince1970: 1_762_700_000)
        #expect(AgentFormat.when(now - 60, now: now, calendar: cal).hasPrefix("today "))
        #expect(AgentFormat.when(now - 86_400, now: now, calendar: cal).hasPrefix("yesterday "))
        #expect(AgentFormat.when(now - 86_400 * 400, now: now, calendar: cal).count == 10)
        #expect(AgentFormat.when(.distantPast, now: now, calendar: cal) == "?")
    }

    @Test("Snippets centre on the match and stay one line")
    func snippet() {
        let text = String(repeating: "filler words here ", count: 20) + "the invoice is attached\n\nthanks"
        let s = AgentFormat.snippet(text, terms: ["invoice"], width: 60)
        #expect(s.contains("invoice"))
        #expect(s.hasPrefix("…"))
        #expect(!s.contains("\n"))
        #expect(AgentFormat.snippet("short\ntext") == "short text")
    }

    @Test("ISO timestamps parse with or without fractions")
    func iso() {
        #expect(AgentFormat.parseISO("2026-01-02T03:04:05.678Z") != nil)
        #expect(AgentFormat.parseISO("2026-01-02T03:04:05Z") != nil)
        #expect(AgentFormat.parseISO("nope") == nil)
    }
}

@Suite("Search")
struct AgentSearchTests {
    @Test("Store hits carry the conversation id and kind")
    func storeHits() throws {
        let store = try MessageStore.inMemory()
        try store.upsert(account: Account(id: "mail", kind: .email, label: "Mail", selfHandle: "me@x.com", colorHex: "#000"))
        try store.upsert(account: Account(id: "bp", kind: .matrix, label: "Beeper", selfHandle: "@me:x", colorHex: "#000"))
        _ = try store.ingest(accountID: "mail", kind: .email, message: IncomingMessage(
            externalID: "<m1@x.com>", threadKey: "t1", threadTitle: "Invoice", participants: ["a@x.com"],
            senderName: "Ann", senderHandle: "a@x.com", sentAt: Date(timeIntervalSince1970: 10), subject: "Invoice",
            body: "the quarterly invoice"))
        _ = try store.ingest(accountID: "bp", kind: .matrix, message: IncomingMessage(
            externalID: "$e1", threadKey: "!room:beeper.com", threadTitle: "Ben", participants: ["@ben:x"],
            senderName: "Ben", senderHandle: "@ben:x", sentAt: Date(timeIntervalSince1970: 20), body: "did the invoice land"))
        let hits = try store.search("invoice")
        let mail = try #require(hits.first { $0.message.accountID == "mail" })
        let chat = try #require(hits.first { $0.message.accountID == "bp" })
        #expect(mail.conversationKind == .email)
        #expect(mail.message.externalID == "<m1@x.com>")
        #expect(chat.conversationKind == .matrix)
        #expect(chat.conversationExternalID == "!room:beeper.com")
    }

    @Test("iMessage search matches text, attributed bodies and sender names")
    func imessage() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("agent-search-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let path = dir.appendingPathComponent("chat.db").path
        var db: OpaquePointer?
        #expect(sqlite3_open(path, &db) == SQLITE_OK)
        let schema = """
        CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
        CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT, chat_identifier TEXT, display_name TEXT, service_name TEXT);
        CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
        CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
        CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT, text TEXT, attributedBody BLOB, date INTEGER,
          is_from_me INTEGER, is_read INTEGER, handle_id INTEGER, cache_has_attachments INTEGER, associated_message_type INTEGER);
        INSERT INTO handle VALUES (1, '+15550100'), (2, '+15550111');
        INSERT INTO chat VALUES (1, 'iMessage;-;+15550100', '+15550100', '', 'iMessage'), (2, 'iMessage;-;+15550111', '+15550111', '', 'SMS');
        INSERT INTO chat_handle_join VALUES (1, 1), (2, 2);
        INSERT INTO message VALUES (1, 'g1', 'Dinner on Friday?', NULL, 100, 0, 1, 1, 0, 0);
        INSERT INTO message VALUES (2, 'g2', 'sounds good', NULL, 200, 1, 1, 0, 0, 0);
        INSERT INTO message VALUES (3, 'g3', NULL, NULL, 300, 0, 0, 2, 0, 0);
        INSERT INTO message VALUES (4, 'g4', 'unrelated', NULL, 400, 0, 0, 2, 0, 0);
        INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (2, 3), (2, 4);
        """
        #expect(sqlite3_exec(db, schema, nil, nil, nil) == SQLITE_OK)
        var blob = Data("streamtyped\u{81}\u{e8}\u{03}\u{84}\u{01}@\u{84}\u{84}\u{84}\u{12}NSAttributedString\u{00}\u{84}\u{84}\u{08}NSObject\u{00}\u{85}\u{92}\u{84}\u{84}\u{84}\u{08}NSString".utf8)
        blob.append(contentsOf: [0x01, 0x94, 0x84, 0x01, 0x2B])
        let body = Array("Friday dinner works".utf8)
        blob.append(UInt8(body.count)); blob.append(contentsOf: body); blob.append(contentsOf: [0x86, 0x84])
        var stmt: OpaquePointer?
        sqlite3_prepare_v2(db, "UPDATE message SET attributedBody = ? WHERE ROWID = 3", -1, &stmt, nil)
        _ = blob.withUnsafeBytes { sqlite3_bind_blob(stmt, 1, $0.baseAddress, Int32(blob.count), nil) }
        #expect(sqlite3_step(stmt) == SQLITE_DONE)
        sqlite3_finalize(stmt)
        sqlite3_close(db)

        let reader = IMessageReader(path: path, contacts: ["15550100": "Test Person"])
        let dinner = try reader.search("dinner friday")
        #expect(dinner.map(\.guid) == ["g3", "g1"])
        #expect(dinner.last?.senderName == "Test Person")
        #expect(dinner.first?.chatGUID == "iMessage;-;+15550111")
        let byName = try reader.search("test person")
        #expect(byName.map(\.guid) == ["g1"])
        #expect(try reader.search("nothing here").isEmpty)
    }
}
