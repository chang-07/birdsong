import Testing
import Foundation
@testable import OmniboxKit

@Suite("Unified store")
struct MessageStoreTests {

    private func makeStore() throws -> MessageStore {
        let store = try MessageStore.inMemory()
        try store.upsert(account: Account(id: "mail", kind: .email, label: "Mail",
                                          selfHandle: "me@x.com", colorHex: "#0A84FF"))
        try store.upsert(account: Account(id: "mx", kind: .matrix, label: "Matrix",
                                          selfHandle: "@me:x.com", colorHex: "#34C759"))
        return store
    }

    private func message(
        externalID: String = "e1", threadKey: String = "t1", title: String = "Thread",
        participants: [String] = ["a@x.com", "me@x.com"], sender: String = "a@x.com",
        at seconds: TimeInterval = 1000, body: String = "hello",
        outbound: Bool = false, read: Bool = false
    ) -> IncomingMessage {
        IncomingMessage(
            externalID: externalID, threadKey: threadKey, threadTitle: title,
            participants: participants, senderName: "A", senderHandle: sender,
            sentAt: Date(timeIntervalSince1970: seconds), body: body,
            outbound: outbound, read: read
        )
    }

    @Test("Replaying a message does not duplicate it")
    func ingestIsIdempotent() throws {
        let store = try makeStore()
        #expect(try store.ingest(accountID: "mail", kind: .email, message: message()) != nil)
        #expect(try store.ingest(accountID: "mail", kind: .email, message: message()) == nil)

        let feed = try store.feed()
        #expect(feed.count == 1)
        #expect(try store.conversation(id: feed[0].id)?.messages.count == 1)
    }

    @Test("The same external id on two accounts stays two messages")
    func externalIDsAreScopedPerAccount() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email, message: message())
        try store.ingest(accountID: "mx", kind: .matrix, message: message())
        #expect(try store.feed().count == 2)
    }

    @Test("The feed merges every account into one timeline, newest first")
    func feedMergesAccounts() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "a", threadKey: "ta", title: "Older mail", at: 100))
        try store.ingest(accountID: "mx", kind: .matrix,
                         message: message(externalID: "b", threadKey: "tb", title: "Newer room", at: 900))
        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "c", threadKey: "tc", title: "Middle", at: 500))

        let feed = try store.feed()
        #expect(feed.map(\.conversation.title) == ["Newer room", "Middle", "Older mail"])
        #expect(feed.map(\.accountLabel) == ["Matrix", "Mail", "Mail"])
    }

    @Test("Replies group into one conversation, in send order")
    func repliesGroupTogether() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "m1", at: 300, body: "second"))
        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "m0", at: 100, body: "first"))

        let feed = try store.feed()
        #expect(feed.count == 1)
        #expect(feed[0].conversation.lastActivity == Date(timeIntervalSince1970: 300))

        let found = try store.conversation(id: feed[0].id)
        let thread = try #require(found)
        #expect(thread.messages.map(\.body) == ["first", "second"])
    }

    @Test("Unread is counted per conversation, and clearing it sticks")
    func unreadCounting() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email, message: message(externalID: "u1", at: 1000))
        try store.ingest(accountID: "mail", kind: .email, message: message(externalID: "u2", at: 1100))
        let firstItem = try store.feed().first
        let id = try #require(firstItem?.id)

        #expect(try store.feed()[0].conversation.unreadCount == 2)
        #expect(try store.counts().unread == 1)

        try store.markRead(conversationID: id, read: true)
        #expect(try store.feed()[0].conversation.unreadCount == 0)
        #expect(try store.counts().unread == 0)
    }

    @Test("Outbound messages are never unread")
    func outboundIsAlwaysRead() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email, message: message(externalID: "o1", outbound: true))
        #expect(try store.feed()[0].conversation.unreadCount == 0)
    }

    @Test("Archiving hides a thread until new mail arrives")
    func archiveAndRevive() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email, message: message(externalID: "a1"))
        let firstItem = try store.feed().first
        let id = try #require(firstItem?.id)

        try store.setArchived(conversationID: id, archived: true)
        #expect(try store.feed().isEmpty)
        #expect(try store.feed(FeedQuery(filter: .archived)).count == 1)

        try store.ingest(accountID: "mail", kind: .email, message: message(externalID: "a2", at: 2000))
        #expect(try store.feed().count == 1)
    }

    @Test("Sending a reply does not pull a thread back out of the archive")
    func outboundDoesNotUnarchive() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email, message: message(externalID: "b1"))
        let firstItem = try store.feed().first
        let id = try #require(firstItem?.id)
        try store.setArchived(conversationID: id, archived: true)

        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "b2", at: 2000, outbound: true))
        #expect(try store.feed().isEmpty)
    }

    @Test("Unread and per-account filters")
    func filters() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email, message: message(externalID: "f1", threadKey: "tf1"))
        try store.ingest(accountID: "mx", kind: .matrix,
                         message: message(externalID: "f2", threadKey: "tf2", at: 2000))
        let mailItem = try store.feed(FeedQuery(accountID: "mail")).first
        let mailID = try #require(mailItem?.id)
        try store.markRead(conversationID: mailID, read: true)

        #expect(try store.feed(FeedQuery(filter: .unread)).count == 1)
        #expect(try store.feed(FeedQuery(accountID: "mx")).count == 1)
    }

    @Test("Search spans accounts and survives hostile input")
    func searchIsSafeAndBroad() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "s1", threadKey: "ts1", body: "quarterly invoice attached"))
        try store.ingest(accountID: "mx", kind: .matrix,
                         message: message(externalID: "s2", threadKey: "ts2", body: "invoice for the room"))

        #expect(try store.search("invoice").count == 2)
        #expect(try store.search("quarterly").count == 1)
        #expect(try store.search("inv").count == 2, "the last term matches as a prefix while typing")
        #expect(try store.search("quarterly invoice").count == 1, "terms are ANDed")
        #expect(try store.search("zzz").isEmpty)

        // FTS5 operators arriving from the search field must be inert, not syntax.
        for hostile in ["\"", "a OR b", "x NEAR y", "*", "()", "AND", "\"\"\"", "a*b", "^", "NOT"] {
            _ = try store.search(hostile)
        }
    }

    @Test("The search index follows deletes through the cascade")
    func searchIndexFollowsDeletes() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email, message: message(externalID: "d1", body: "ephemeral"))
        #expect(try store.search("ephemeral").count == 1)

        try store.executeRaw("DELETE FROM conversations")
        #expect(try store.search("ephemeral").isEmpty)
    }

    @Test("Participants accumulate as a thread grows")
    func participantsAccumulate() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "p1", participants: ["a@x.com", "me@x.com"]))
        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "p2", participants: ["b@x.com", "me@x.com"], at: 1100))

        #expect(try store.feed()[0].conversation.participants.sorted()
                == ["a@x.com", "b@x.com", "me@x.com"])
    }

    @Test("Sync cursors round-trip per account")
    func syncCursors() throws {
        let store = try makeStore()
        try store.setSyncState(accountID: "mail", key: "lastuid", value: "42")
        try store.setSyncState(accountID: "mx", key: "lastuid", value: "7")
        try store.setSyncState(accountID: "mail", key: "lastuid", value: "43")

        #expect(try store.syncState(accountID: "mail", key: "lastuid") == "43")
        #expect(try store.syncState(accountID: "mx", key: "lastuid") == "7")
        #expect(try store.syncState(accountID: "mail", key: "missing") == nil)
    }

    @Test("List previews collapse whitespace to a single line")
    func previewIsOneLine() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mail", kind: .email,
                         message: message(externalID: "w1", body: "line one\n\n   line   two\t"))
        #expect(try store.feed()[0].preview == "line one line two")
    }
}
