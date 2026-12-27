import XCTest
@testable import Birdsong

final class DemoServiceTests: XCTestCase {
    func testConversationsPageInOrderWithoutGapsOrRepeats() async throws {
        let service = makeService()
        var seen: [Conversation] = []
        var cursor: PageCursor?
        repeat {
            let page = try await service.conversations(.inbox, after: cursor, limit: 7)
            seen += page.items
            cursor = page.next
        } while cursor != nil
        XCTAssertEqual(Set(seen.map(\.id)).count, seen.count)
        XCTAssertEqual(seen.map(\.lastActivity), seen.map(\.lastActivity).sorted(by: >))
        XCTAssertFalse(seen.contains(where: \.isArchived))
        XCTAssertGreaterThan(seen.count, 20, "the demo inbox should need more than one page")
    }

    func testMessagesPageBackwardsAndStayOldestFirst() async throws {
        let service = makeService()
        let first = try await service.messages(in: "c-climb", before: nil, limit: 40)
        XCTAssertEqual(first.items.count, 40)
        XCTAssertEqual(first.items.map(\.sentAt), first.items.map(\.sentAt).sorted())
        let older = try await service.messages(in: "c-climb", before: first.next, limit: 40)
        XCTAssertLessThan(try XCTUnwrap(older.items.last).sentAt, try XCTUnwrap(first.items.first).sentAt)
    }

    func testUnknownConversationThrows() async {
        let service = makeService()
        do {
            _ = try await service.conversation(id: "nope")
            XCTFail("expected notFound")
        } catch {
            XCTAssertEqual(error as? BirdsongError, .notFound)
        }
    }

    func testSendEmitsChanges() async throws {
        let service = makeService()
        let stream = await service.changes()
        try await service.perform(.send(conversationID: "c-maya", body: "On my way", subject: nil))
        var iterator = stream.makeAsyncIterator()
        guard case let .messageAdded(m)? = await iterator.next() else { return XCTFail("expected messageAdded") }
        XCTAssertEqual(m.body, "On my way")
        XCTAssertTrue(m.isFromMe)
        guard case let .conversationUpdated(c)? = await iterator.next() else { return XCTFail("expected conversationUpdated") }
        XCTAssertEqual(c.snippet, "You: On my way")
    }

    func testCommandsNeedPairing() async {
        let service = makeService(paired: false)
        do {
            try await service.perform(.markRead(conversationID: "c-maya"))
            XCTFail("expected notPaired")
        } catch {
            XCTAssertEqual(error as? BirdsongError, .notPaired)
        }
    }

    func testDemoDataHasNoRealLookingPhoneNumbers() {
        // Demo numbers stay in the fictional 555-01xx range.
        let snap = DemoData.make(now: testNow)
        for c in snap.conversations {
            for p in c.participants where p.handle.hasPrefix("+") {
                XCTAssertTrue(p.handle.contains("555 01"), "\(p.handle) is outside the demo range")
            }
        }
    }
}
