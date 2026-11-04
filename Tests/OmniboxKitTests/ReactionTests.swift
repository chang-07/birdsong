import Testing
import Foundation
@testable import OmniboxKit

@Test func shortcodesBecomeEmoji() {
    #expect(MessageText.emojify("lol :sob: :skull:") == "lol 😭 💀")
    #expect(MessageText.emojify("urn:li:activity:5") == "urn:li:activity:5")
    #expect(MessageText.emojify(":notarealcode:") == ":notarealcode:")
}

@Test func tapbackTypesMapToEmoji() {
    #expect(IMessageReader.tapbackEmoji(type: 2000, custom: "") == "❤️")
    #expect(IMessageReader.tapbackEmoji(type: 3003, custom: "") == "😂")
    #expect(IMessageReader.tapbackEmoji(type: 2006, custom: "😭") == "😭")
    #expect(IMessageReader.tapbackEmoji(type: 2006, custom: "") == nil)
}

@Test func reactionsRoundTripThroughStore() throws {
    let store = try MessageStore.inMemory()
    try store.upsert(account: Account(id: "acct", kind: .matrix, label: "Chat", selfHandle: "me", colorHex: "#000000"))
    let msg = IncomingMessage(externalID: "m1", threadKey: "t1", threadTitle: "T", participants: ["a"],
                              senderName: "A", senderHandle: "a", sentAt: Date(), body: "hi")
    let conv = try #require(try store.ingest(accountID: "acct", kind: .matrix, message: msg))
    #expect(try store.setReactions(accountID: "acct", externalID: "m1", reactions: ["😭", "😭"]) == conv)
    #expect(try store.setReactions(accountID: "acct", externalID: "m1", reactions: ["😭", "😭"]) == nil)
    #expect(try store.conversation(id: conv)?.messages.first?.reactions == ["😭", "😭"])
}
