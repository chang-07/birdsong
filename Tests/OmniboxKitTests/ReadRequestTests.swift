import Testing
import Foundation
@testable import OmniboxKit

@Suite("Mark read requests")
struct ReadRequestTests {
    private func message(_ id: String, thread: String, read: Bool = false) -> IncomingMessage {
        IncomingMessage(externalID: id, threadKey: thread, threadTitle: thread, participants: ["a"],
                        senderName: "A", senderHandle: "a", sentAt: Date(timeIntervalSince1970: 1000),
                        body: "hi", outbound: false, read: read)
    }

    @Test("Unread conversations filter by kind and external id")
    func unreadQuery() throws {
        let store = try MessageStore.inMemory()
        try store.upsert(account: Account(id: "mail", kind: .email, label: "Mail", selfHandle: "me", colorHex: "#000000"))
        try store.upsert(account: Account(id: "mx", kind: .matrix, label: "Chat", selfHandle: "me", colorHex: "#000000"))
        try store.ingest(accountID: "mail", kind: .email, message: message("1", thread: "m1"))
        try store.ingest(accountID: "mx", kind: .matrix, message: message("2", thread: "c1"))
        try store.ingest(accountID: "mx", kind: .matrix, message: message("3", thread: "c2", read: true))

        #expect(try store.unreadConversations().count == 2)
        #expect(try store.unreadConversations(kind: .email).map(\.title) == ["m1"])
        #expect(try store.unreadConversations(externalIDs: ["c1"]).map(\.title) == ["c1"])
        #expect(try store.unreadConversations(externalIDs: ["c2"]).isEmpty)
        #expect(try store.unreadConversations(externalIDs: []).isEmpty)
    }

    @Test("Requests drain once, deduplicated")
    func queue() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try ReadRequests.enqueue(["a", "b"], in: dir)
        try ReadRequests.enqueue(["b", "c"], in: dir)
        #expect(Set(ReadRequests.drain(in: dir)) == ["a", "b", "c"])
        #expect(ReadRequests.drain(in: dir).isEmpty)
    }
}
