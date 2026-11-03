import XCTest
@testable import OmniboxKit

final class MailOutboxTests: XCTestCase {
    func testEnvelopeRoundTrips() throws {
        let store = try MessageStore.inMemory()
        let env = MailEnvelope(to: ["a@x.com"], cc: ["b@y.com"], subject: "Re: hi",
                               inReplyTo: "<m1@x>", references: ["<m0@x>", "<m1@x>"])
        let item = try store.enqueueDraft(accountID: "acct", conversationID: "<m1@x>", conversationExternalID: "<m1@x>",
                                          network: "Mail", body: "yo", envelope: env)
        XCTAssertEqual(item.status, .pending)
        XCTAssertEqual(try store.outboxItem(id: item.id)?.envelope, env)
    }

    func testChatDraftHasNoEnvelope() throws {
        let store = try MessageStore.inMemory()
        let item = try store.enqueueDraft(accountID: "beeper", conversationID: "c", conversationExternalID: "c", body: "x")
        XCTAssertNil(item.envelope)
    }

    func testReplyHeadersIncludeCcAndThreading() {
        let data = MessageBuilder.reply(fromName: "Me", fromAddress: "me@x.com", to: ["a@x.com"], cc: ["b@y.com"],
                                        subject: "Re: hi", body: "yo", inReplyTo: "<m1@x>", references: ["<m1@x>"])
        let text = String(decoding: data, as: UTF8.self)
        XCTAssertTrue(text.contains("Cc: b@y.com"))
        XCTAssertTrue(text.contains("In-Reply-To: <m1@x>"))
        XCTAssertTrue(text.contains("References: <m1@x>"))
    }
}
