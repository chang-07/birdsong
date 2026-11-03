import Testing
import Foundation
@testable import OmniboxKit

@Suite("Agent send gate")
struct OutboxTests {

    private func makeStore() throws -> MessageStore { try MessageStore.inMemory() }

    /// A dispatcher that records what it was asked to send, so a test can tell
    /// whether a draft actually left the gate.
    private final class Recorder: @unchecked Sendable {
        var sends: [(String, String, String)] = []
        var fail = false
        func dispatch(_ item: OutboxItem) async throws {
            if fail { throw ConnectorError("boom") }
            sends.append((item.accountID, item.conversationExternalID, item.body))
        }
    }

    @Test("A draft lands as pending and is not dispatched on its own")
    func draftIsPending() async throws {
        let store = try makeStore()
        let rec = Recorder()
        let svc = OutboxService(store: store, dispatch: rec.dispatch)
        let item = try await svc.draft(accountID: "beeper", conversationID: "c1",
                                       conversationExternalID: "!room", network: "instagram", body: "hi")
        #expect(item.status == .pending)
        #expect(rec.sends.isEmpty)
        #expect(try await svc.pending().count == 1)
    }

    @Test("Approval dispatches and marks sent")
    func approveDispatches() async throws {
        let store = try makeStore()
        let rec = Recorder()
        let svc = OutboxService(store: store, dispatch: rec.dispatch)
        let item = try await svc.draft(accountID: "beeper", conversationID: "c1",
                                       conversationExternalID: "!room", network: "instagram", body: "hi")
        let sent = try await svc.approve(id: item.id)
        #expect(sent.status == .sent)
        #expect(rec.sends.count == 1)
        #expect(rec.sends.first?.2 == "hi")
        #expect(try await svc.pending().isEmpty)
    }

    @Test("Rejection never dispatches")
    func rejectDoesNotSend() async throws {
        let store = try makeStore()
        let rec = Recorder()
        let svc = OutboxService(store: store, dispatch: rec.dispatch)
        let item = try await svc.draft(accountID: "beeper", conversationID: "c1",
                                       conversationExternalID: "!room", network: "instagram", body: "hi")
        try await svc.reject(id: item.id)
        #expect(rec.sends.isEmpty)
        #expect(try store.outboxItem(id: item.id)?.status == .rejected)
    }

    @Test("Discord is blocked by policy even once approved")
    func discordBlocked() async throws {
        let store = try makeStore()
        let rec = Recorder()
        let svc = OutboxService(store: store, dispatch: rec.dispatch)
        let item = try await svc.draft(accountID: "beeper", conversationID: "c1",
                                       conversationExternalID: "dm", network: "Discord", body: "hi")
        await #expect(throws: OutboxService.OutboxError.self) {
            try await svc.approve(id: item.id)
        }
        #expect(rec.sends.isEmpty)
        #expect(try store.outboxItem(id: item.id)?.status == .failed)
    }

    @Test("A dispatch failure marks the item failed and records the error")
    func dispatchFailure() async throws {
        let store = try makeStore()
        let rec = Recorder(); rec.fail = true
        let svc = OutboxService(store: store, dispatch: rec.dispatch)
        let item = try await svc.draft(accountID: "beeper", conversationID: "c1",
                                       conversationExternalID: "!room", network: "instagram", body: "hi")
        await #expect(throws: Error.self) { try await svc.approve(id: item.id) }
        let after = try store.outboxItem(id: item.id)
        #expect(after?.status == .failed)
        #expect(after?.error != nil)
    }

    @Test("autoApprove sends in one step for test harnesses")
    func autoApprove() async throws {
        let store = try makeStore()
        let rec = Recorder()
        let svc = OutboxService(store: store, policy: .init(autoApprove: true), dispatch: rec.dispatch)
        let item = try await svc.draft(accountID: "beeper", conversationID: "c1",
                                       conversationExternalID: "!room", network: "whatsapp", body: "hi")
        #expect(item.status == .sent)
        #expect(rec.sends.count == 1)
    }
}
