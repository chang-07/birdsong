import Testing
import Foundation
@testable import OmniboxKit

@Suite("Matrix room naming")
struct MatrixNamingTests {

    @Test("Members are described the way a chat client would")
    func memberDescriptions() {
        let names = [
            "@ana:x": "Ana Reyes", "@ravi:x": "Ravi Patel",
            "@mei:x": "Mei Lin", "@omar:x": "Omar Haddad",
        ]
        #expect(MatrixConnector.describeMembers(["@ana:x"], names: names) == "Ana Reyes")
        #expect(MatrixConnector.describeMembers(["@ana:x", "@ravi:x"], names: names)
                == "Ana Reyes and Ravi Patel")
        #expect(MatrixConnector.describeMembers(["@ana:x", "@ravi:x", "@mei:x"], names: names)
                == "Ana Reyes, Ravi Patel and Mei Lin")
        #expect(MatrixConnector.describeMembers(["@ana:x", "@ravi:x", "@mei:x", "@omar:x"], names: names)
                == "Ana Reyes, Ravi Patel and 2 others")
    }

    @Test("Display names fall back to the localpart when unknown")
    func unknownMembers() {
        #expect(MatrixConnector.describeMembers(["@ana:demo.org"], names: [:]) == "ana")
        #expect(MatrixConnector.localpart("@ana:demo.omnibox") == "ana")
        #expect(MatrixConnector.localpart("not-a-user-id") == "not-a-user-id")
    }

    @Test("Room ids are escaped before going into a URL path")
    func escaping() {
        let escaped = MatrixConnector.escape("!abc:demo.omnibox")
        #expect(!escaped.contains("!"))
        #expect(!escaped.contains(":"))
    }
}

@Suite("Matrix event handling")
struct MatrixEventTests {

    @Test("The reply fallback is stripped, leaving only what was written")
    func stripsReplyFallback() {
        let body = "> <@ana:x> the original message\n> spanning two lines\n\nActually I disagree"
        #expect(MatrixConnector.stripReplyFallback(body) == "Actually I disagree")
    }

    @Test("A body with no fallback is untouched")
    func leavesPlainBodiesAlone() {
        #expect(MatrixConnector.stripReplyFallback("just a message") == "just a message")
        #expect(MatrixConnector.stripReplyFallback("a > b in the middle") == "a > b in the middle")
    }

    @Test("A body that is entirely quotes keeps its text rather than vanishing")
    func allQuotesSurvives() {
        let body = "> <@ana:x> only the quote"
        #expect(MatrixConnector.stripReplyFallback(body) == body)
    }

    @Test("Emotes read as actions")
    func rendersEmotes() {
        var state = MatrixConnector.RoomState()
        state.members = ["@ana:x": "Ana Reyes"]

        #expect(MatrixConnector.render(msgtype: "m.emote", body: "waves", sender: "@ana:x", state: state)
                == "* Ana Reyes waves")
        #expect(MatrixConnector.render(msgtype: "m.text", body: "hello", sender: "@ana:x", state: state)
                == "hello")
        #expect(MatrixConnector.render(msgtype: "m.emote", body: "waves", sender: "@zed:x", state: state)
                == "* zed waves", "an unknown sender still renders")
    }

    @Test("Timestamps come from the server, with a sane fallback")
    func timestamps() {
        let event: [String: Any] = ["origin_server_ts": 1_700_000_000_000.0]
        #expect(MatrixConnector.timestamp(event) == Date(timeIntervalSince1970: 1_700_000_000))
        // A missing timestamp must not produce 1970.
        #expect(MatrixConnector.timestamp([:]).timeIntervalSince1970 > 1_600_000_000)
    }

    @Test("mxc URIs become download URLs")
    func mediaURLs() throws {
        let homeserver = try #require(URL(string: "https://matrix.org"))
        let url = MatrixConnector.downloadURL(for: "mxc://matrix.org/AbCdEf123", homeserver: homeserver)
        #expect(url?.absoluteString
                == "https://matrix.org/_matrix/client/v1/media/download/matrix.org/AbCdEf123")

        #expect(MatrixConnector.downloadURL(for: "https://not-mxc", homeserver: homeserver) == nil)
        #expect(MatrixConnector.downloadURL(for: "mxc://incomplete", homeserver: homeserver) == nil)
    }
}

@Suite("Matrix errors")
struct MatrixErrorTests {

    @Test("Token problems are recognised as auth failures")
    func authFailures() {
        #expect(MatrixError("bad", status: 401).isAuthFailure)
        #expect(MatrixError("bad", status: 403, errorCode: "M_UNKNOWN_TOKEN").isAuthFailure)
        #expect(MatrixError("bad", status: 403, errorCode: "M_MISSING_TOKEN").isAuthFailure)

        // A plain 403 is a permission problem, not a reason to throw the token away.
        #expect(!MatrixError("forbidden", status: 403, errorCode: "M_FORBIDDEN").isAuthFailure)
        #expect(!MatrixError("boom", status: 500).isAuthFailure)
    }

    @Test("Rate limiting carries the wait the server asked for")
    func rateLimiting() {
        let limited = MatrixError("slow down", status: 429,
                                  errorCode: "M_LIMIT_EXCEEDED", retryAfter: 2500)
        #expect(limited.retryAfter == 2500)
        #expect(!limited.isAuthFailure, "backing off is not a sign-in problem")
        #expect(MatrixError("boom", status: 500).retryAfter == nil)
    }
}

@Suite("Matrix through the store")
struct MatrixStoreTests {

    /// Builds a connector context wired to a real store, so the delivery,
    /// edit, and redaction paths can be exercised end to end.
    private func makeContext(store: MessageStore) throws -> ConnectorContext {
        try store.upsert(account: Account(
            id: "mx", kind: .matrix, label: "Matrix",
            selfHandle: "@me:x", colorHex: "#4DAB6D"
        ))
        return ConnectorContext(
            store: store, accountID: "mx", kind: .matrix,
            onDelivered: { _ in }, onStatus: { _, _ in }
        )
    }

    private func message(id: String, body: String, at seconds: TimeInterval = 1000) -> IncomingMessage {
        IncomingMessage(
            externalID: id, threadKey: "!room:x", threadTitle: "Engineering",
            participants: ["@ana:x", "@me:x"], senderName: "Ana Reyes", senderHandle: "@ana:x",
            sentAt: Date(timeIntervalSince1970: seconds), body: body
        )
    }

    @Test("An edit rewrites the original message in place")
    func editsApplyInPlace() throws {
        let store = try MessageStore.inMemory()
        let context = try makeContext(store: store)

        context.deliver(message(id: "$evt1", body: "teh deploy is out"))
        context.amend(externalID: "$evt1", body: "the deploy is out")

        let feed = try store.feed()
        #expect(feed.count == 1, "an edit must not create a second message")

        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.count == 1)
        #expect(thread.messages.first?.body == "the deploy is out")
    }

    @Test("An edit to something never seen is ignored")
    func editsForUnknownEvents() throws {
        let store = try MessageStore.inMemory()
        let context = try makeContext(store: store)

        context.amend(externalID: "$never-seen", body: "ghost")
        #expect(try store.feed().isEmpty)
    }

    @Test("An edited message is findable by its new text, not its old")
    func editsReindexForSearch() throws {
        let store = try MessageStore.inMemory()
        let context = try makeContext(store: store)

        context.deliver(message(id: "$evt1", body: "kubernetes rollout"))
        #expect(try store.search("kubernetes").count == 1)

        context.amend(externalID: "$evt1", body: "terraform rollout")
        #expect(try store.search("terraform").count == 1)
        #expect(try store.search("kubernetes").isEmpty, "the FTS index must follow the edit")
    }

    @Test("A redaction removes the message and its search entry")
    func redactionsRemove() throws {
        let store = try MessageStore.inMemory()
        let context = try makeContext(store: store)

        context.deliver(message(id: "$evt1", body: "regrettable", at: 1000))
        context.deliver(message(id: "$evt2", body: "innocent", at: 2000))
        context.redact(externalID: "$evt1")

        let feed = try store.feed()
        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.map(\.body) == ["innocent"])
        #expect(try store.search("regrettable").isEmpty)
    }

    @Test("A room rename retitles the existing conversation")
    func renamesApply() throws {
        let store = try MessageStore.inMemory()
        let context = try makeContext(store: store)

        context.deliver(message(id: "$evt1", body: "hello"))
        context.rename(threadKey: "!room:x", title: "Platform")

        #expect(try store.feed().first?.conversation.title == "Platform")
    }

    @Test("Replaying the same event is still idempotent")
    func replayIsIdempotent() throws {
        let store = try MessageStore.inMemory()
        let context = try makeContext(store: store)

        #expect(context.deliver(message(id: "$evt1", body: "once")))
        #expect(!context.deliver(message(id: "$evt1", body: "once")))
        #expect(try store.feed().count == 1)
    }
}

@Suite("Matrix sync parsing")
struct MatrixSyncTests {

    private func makeConnector(store: MessageStore) throws -> MatrixConnector {
        try store.upsert(account: Account(
            id: "mx", kind: .matrix, label: "Matrix", selfHandle: "@me:x", colorHex: "#4DAB6D"
        ))
        return MatrixConnector(
            account: Account(id: "mx", kind: .matrix, label: "Matrix",
                             selfHandle: "@me:x", colorHex: "#4DAB6D"),
            homeserver: URL(string: "https://x")!,
            accountID: "mx"
        )
    }

    private func context(_ store: MessageStore) -> ConnectorContext {
        ConnectorContext(store: store, accountID: "mx", kind: .matrix,
                         onDelivered: { _ in }, onStatus: { _, _ in })
    }

    private func json(_ text: String) throws -> [String: Any] {
        let object = try JSONSerialization.jsonObject(with: Data(text.utf8))
        return try #require(object as? [String: Any])
    }

    @Test("A named room's messages land with sender display names")
    func parsesNamedRoom() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        let payload = try json("""
        {"rooms":{"join":{"!eng:x":{
          "state":{"events":[
            {"type":"m.room.name","state_key":"","content":{"name":"Engineering"}},
            {"type":"m.room.member","state_key":"@ana:x",
             "content":{"membership":"join","displayname":"Ana Reyes"}},
            {"type":"m.room.member","state_key":"@me:x","content":{"membership":"join"}}
          ]},
          "timeline":{"events":[
            {"type":"m.room.message","event_id":"$a","sender":"@ana:x",
             "origin_server_ts":1700000000000,
             "content":{"msgtype":"m.text","body":"deploy is out"}}
          ]}
        }}}}
        """)
        await connector.process(sync: payload)

        let feed = try store.feed()
        #expect(feed.count == 1)
        #expect(feed[0].conversation.title == "Engineering")

        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.first?.body == "deploy is out")
        #expect(thread.messages.first?.senderName == "Ana Reyes",
                "the display name is used, not the localpart")
        #expect(thread.messages.first?.outbound == false)
    }

    @Test("An unnamed room is named after the people in it")
    func namesUnnamedRoomsByMembers() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        let payload = try json("""
        {"rooms":{"join":{"!dm:x":{
          "summary":{"m.heroes":["@ana:x"]},
          "state":{"events":[
            {"type":"m.room.member","state_key":"@ana:x",
             "content":{"membership":"join","displayname":"Ana Reyes"}}
          ]},
          "timeline":{"events":[
            {"type":"m.room.message","event_id":"$b","sender":"@ana:x",
             "origin_server_ts":1700000000000,
             "content":{"msgtype":"m.text","body":"hey"}}
          ]}
        }}}}
        """)
        await connector.process(sync: payload)

        #expect(try store.feed().first?.conversation.title == "Ana Reyes")
    }

    @Test("A canonical alias is used when there is no name")
    func fallsBackToAlias() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        let payload = try json("""
        {"rooms":{"join":{"!pub:x":{
          "state":{"events":[
            {"type":"m.room.canonical_alias","state_key":"","content":{"alias":"#swift:x"}}
          ]},
          "timeline":{"events":[
            {"type":"m.room.message","event_id":"$c","sender":"@ana:x",
             "origin_server_ts":1700000000000,
             "content":{"msgtype":"m.text","body":"hello"}}
          ]}
        }}}}
        """)
        await connector.process(sync: payload)

        #expect(try store.feed().first?.conversation.title == "#swift:x")
    }

    @Test("An edit and a redaction in the timeline both apply")
    func appliesEditsAndRedactions() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        let first = try json("""
        {"rooms":{"join":{"!eng:x":{
          "state":{"events":[{"type":"m.room.name","state_key":"","content":{"name":"Engineering"}}]},
          "timeline":{"events":[
            {"type":"m.room.message","event_id":"$typo","sender":"@ana:x",
             "origin_server_ts":1700000000000,
             "content":{"msgtype":"m.text","body":"teh deploy"}},
            {"type":"m.room.message","event_id":"$gone","sender":"@ana:x",
             "origin_server_ts":1700000001000,
             "content":{"msgtype":"m.text","body":"oops wrong channel"}}
          ]}
        }}}}
        """)
        await connector.process(sync: first)

        let second = try json("""
        {"rooms":{"join":{"!eng:x":{"timeline":{"events":[
          {"type":"m.room.message","event_id":"$edit","sender":"@ana:x",
           "origin_server_ts":1700000002000,
           "content":{"msgtype":"m.text","body":"* the deploy",
                      "m.new_content":{"msgtype":"m.text","body":"the deploy"},
                      "m.relates_to":{"rel_type":"m.replace","event_id":"$typo"}}},
          {"type":"m.room.redaction","event_id":"$red","sender":"@ana:x",
           "origin_server_ts":1700000003000,"redacts":"$gone","content":{}}
        ]}}}}}
        """)
        await connector.process(sync: second)

        let feed = try store.feed()
        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.map(\.body) == ["the deploy"],
                "the edit rewrote one message and the redaction removed the other")
    }

    @Test("A reply keeps only what was actually written")
    func stripsReplyQuoteOnIngest() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        let payload = try json("""
        {"rooms":{"join":{"!eng:x":{"timeline":{"events":[
          {"type":"m.room.message","event_id":"$r","sender":"@ana:x",
           "origin_server_ts":1700000000000,
           "content":{"msgtype":"m.text",
                      "body":"> <@me:x> shall we ship\\n\\nyes let's ship",
                      "m.relates_to":{"m.in_reply_to":{"event_id":"$x"}}}}
        ]}}}}}
        """)
        await connector.process(sync: payload)

        let feed = try store.feed()
        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.first?.body == "yes let's ship")
    }

    @Test("An encrypted message is shown as locked rather than silently dropped")
    func surfacesEncryptedMessages() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        let payload = try json("""
        {"rooms":{"join":{"!secret:x":{
          "state":{"events":[
            {"type":"m.room.encryption","state_key":"","content":{"algorithm":"m.megolm.v1.aes-sha2"}},
            {"type":"m.room.name","state_key":"","content":{"name":"Private"}}
          ]},
          "timeline":{"events":[
            {"type":"m.room.encrypted","event_id":"$e","sender":"@ana:x",
             "origin_server_ts":1700000000000,"content":{"ciphertext":"AAAA"}}
          ]}
        }}}}
        """)
        await connector.process(sync: payload)

        let feed = try store.feed()
        #expect(feed.count == 1, "an encrypted room still appears in the inbox")
        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.first?.body.contains("Encrypted") == true)
    }

    @Test("Your own messages are marked outbound")
    func detectsOwnMessages() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        let payload = try json("""
        {"rooms":{"join":{"!eng:x":{"timeline":{"events":[
          {"type":"m.room.message","event_id":"$mine","sender":"@me:x",
           "origin_server_ts":1700000000000,
           "content":{"msgtype":"m.text","body":"on it"}}
        ]}}}}}
        """)
        await connector.process(sync: payload)

        let feed = try store.feed()
        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.first?.outbound == true)
        #expect(feed[0].conversation.unreadCount == 0, "your own message is never unread")
    }

    @Test("An image message carries a resolvable download URL")
    func attachesMedia() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        let payload = try json("""
        {"rooms":{"join":{"!eng:x":{"timeline":{"events":[
          {"type":"m.room.message","event_id":"$img","sender":"@ana:x",
           "origin_server_ts":1700000000000,
           "content":{"msgtype":"m.image","body":"diagram.png","url":"mxc://x/AbC",
                      "info":{"mimetype":"image/png","size":4096}}}
        ]}}}}}
        """)
        await connector.process(sync: payload)

        let feed = try store.feed()
        let thread = try #require(try store.conversation(id: feed[0].id))
        let attachment = try #require(thread.messages.first?.attachments.first)
        #expect(attachment.filename == "diagram.png")
        #expect(attachment.mimeType == "image/png")
        #expect(attachment.size == 4096)
        #expect(attachment.url?.contains("/_matrix/client/v1/media/download/x/AbC") == true)
    }

    @Test("Leaving a room drops it from tracked state")
    func forgetsLeftRooms() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        await connector.process(sync: try json("""
        {"rooms":{"join":{"!eng:x":{"timeline":{"events":[
          {"type":"m.room.message","event_id":"$a","sender":"@ana:x",
           "origin_server_ts":1700000000000,"content":{"msgtype":"m.text","body":"hi"}}
        ]}}}}}
        """))
        #expect(await connector.rooms["!eng:x"] != nil)

        await connector.process(sync: try json("""
        {"rooms":{"leave":{"!eng:x":{}}}}
        """))
        #expect(await connector.rooms["!eng:x"] == nil)
    }

    @Test("A malformed sync payload is ignored rather than fatal")
    func toleratesGarbage() async throws {
        let store = try MessageStore.inMemory()
        let connector = try makeConnector(store: store)
        await connector.inject(context: context(store))

        await connector.process(sync: [:])
        await connector.process(sync: ["rooms": "not-an-object"])
        await connector.process(sync: try json("""
        {"rooms":{"join":{"!eng:x":{"timeline":{"events":[
          {"type":"m.room.message","event_id":"$bad","sender":"@ana:x","content":{}}
        ]}}}}}
        """))
        #expect(try store.feed().isEmpty)
    }
}

@Suite("Homeserver discovery")
struct HomeserverDiscoveryTests {

    /// The domain in a user id names the identity, not necessarily the server —
    /// @x:beeper.com lives on matrix.beeper.com. Discovery is what bridges that.
    @Test("A user id yields a homeserver guess even without discovery")
    func fallsBackToTheDomain() async {
        let url = await AccountSetup.discoverHomeserver(
            forUserID: "@someone:invalid-domain-that-does-not-exist.example"
        )
        #expect(url?.absoluteString == "https://invalid-domain-that-does-not-exist.example")
    }

    @Test("A malformed user id yields nothing rather than a bad URL")
    func rejectsMalformedIDs() async {
        #expect(await AccountSetup.discoverHomeserver(forUserID: "no-colon-here") == nil)
        #expect(await AccountSetup.discoverHomeserver(forUserID: "") == nil)
        #expect(await AccountSetup.discoverHomeserver(forUserID: "@user:") == nil)
    }
}

@Suite("Deferred decryption")
struct PendingDecryptionTests {

    private func makeStore() throws -> MessageStore {
        let store = try MessageStore.inMemory()
        try store.upsert(account: Account(id: "mx", kind: .matrix, label: "Matrix",
                                          selfHandle: "@me:x", colorHex: "#4DAB6D"))
        return store
    }

    @Test("Ciphertext is kept so a locked message can be retried later")
    func remembersUndecrypted() throws {
        let store = try makeStore()
        try store.rememberUndecrypted(
            accountID: "mx", externalID: "$a", roomID: "!r:x", eventJSON: "{\"ciphertext\":\"AAA\"}"
        )
        #expect(try store.pendingDecryptionCount(accountID: "mx") == 1)

        let pending = try store.pendingDecryption(accountID: "mx")
        #expect(pending.first?.externalID == "$a")
        #expect(pending.first?.roomID == "!r:x")

        try store.clearPendingDecryption(accountID: "mx", externalID: "$a")
        #expect(try store.pendingDecryptionCount(accountID: "mx") == 0)
    }

    @Test("Re-seeing the same event replaces rather than duplicates it")
    func rememberIsIdempotent() throws {
        let store = try makeStore()
        for _ in 0..<3 {
            try store.rememberUndecrypted(
                accountID: "mx", externalID: "$a", roomID: "!r:x", eventJSON: "{}"
            )
        }
        #expect(try store.pendingDecryptionCount(accountID: "mx") == 1)
    }

    @Test("Pending events are scoped to their account")
    func pendingIsPerAccount() throws {
        let store = try makeStore()
        try store.upsert(account: Account(id: "mx2", kind: .matrix, label: "Other",
                                          selfHandle: "@me2:x", colorHex: "#000"))
        try store.rememberUndecrypted(accountID: "mx", externalID: "$a", roomID: "!r:x", eventJSON: "{}")
        try store.rememberUndecrypted(accountID: "mx2", externalID: "$b", roomID: "!r:x", eventJSON: "{}")

        #expect(try store.pendingDecryptionCount(accountID: "mx") == 1)
        #expect(try store.pendingDecryptionCount(accountID: "mx2") == 1)
    }

    @Test("Clearing an account's messages leaves the account itself in place")
    func deleteMessagesKeepsAccount() throws {
        let store = try makeStore()
        try store.ingest(accountID: "mx", kind: .matrix, message: IncomingMessage(
            externalID: "$a", threadKey: "!r:x", threadTitle: "Room",
            participants: ["@me:x"], senderName: "A", senderHandle: "@a:x",
            sentAt: Date(timeIntervalSince1970: 1000), body: "locked"
        ))
        #expect(try store.feed().count == 1)

        try store.deleteMessages(accountID: "mx")
        #expect(try store.feed().isEmpty)
        // Re-ingesting must work, which it would not if the account were gone.
        try store.ingest(accountID: "mx", kind: .matrix, message: IncomingMessage(
            externalID: "$b", threadKey: "!r:x", threadTitle: "Room",
            participants: ["@me:x"], senderName: "A", senderHandle: "@a:x",
            sentAt: Date(timeIntervalSince1970: 2000), body: "readable"
        ))
        #expect(try store.feed().count == 1)
    }
}

@Suite("URL construction")
struct MatrixURLTests {

    @Test("Escaped path segments are not encoded a second time")
    func noDoubleEncoding() throws {
        let homeserver = try #require(URL(string: "https://matrix.beeper.com"))
        let user = MatrixConnector.escape("@changg:beeper.com")
        let url = MatrixConnector.buildURL(
            homeserver: homeserver,
            encodedPath: "/_matrix/client/v3/user/\(user)/account_data/m.secret_storage.default_key",
            query: [:]
        )
        let text = try #require(url?.absoluteString)
        #expect(text.contains("%40changg%3Abeeper%2Ecom")
                || text.contains("%40changg%3Abeeper.com"),
                "the user id keeps its single encoding")
        #expect(!text.contains("%25"), "a %25 means the escapes were encoded again")
    }

    @Test("Query parameters attach and encode correctly")
    func queryEncoding() throws {
        let homeserver = try #require(URL(string: "https://matrix.beeper.com"))
        let url = MatrixConnector.buildURL(
            homeserver: homeserver,
            encodedPath: "/_matrix/client/v3/room_keys/keys",
            query: ["version": "2"]
        )
        #expect(url?.absoluteString == "https://matrix.beeper.com/_matrix/client/v3/room_keys/keys?version=2")
    }
}

@Suite("Sender renames")
struct SenderRenameTests {

    @Test("A late-arriving display name rewrites everything already stored")
    func retroactiveRename() throws {
        let store = try MessageStore.inMemory()
        try store.upsert(account: Account(id: "mx", kind: .matrix, label: "Matrix",
                                          selfHandle: "@me:x", colorHex: "#4DAB6D"))
        let context = ConnectorContext(store: store, accountID: "mx", kind: .matrix,
                                       onDelivered: { _ in }, onStatus: { _, _ in })

        for index in 0..<3 {
            context.deliver(IncomingMessage(
                externalID: "$m\(index)", threadKey: "!r:x", threadTitle: "Chat",
                participants: [], senderName: "discordgo_79645",
                senderHandle: "@discordgo_79645:beeper.com",
                sentAt: Date(timeIntervalSince1970: Double(1000 + index)), body: "msg \(index)"
            ))
        }

        try store.updateSenderName(
            accountID: "mx", handle: "@discordgo_79645:beeper.com", name: "Isabel"
        )

        let feed = try store.feed()
        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.allSatisfy { $0.senderName == "Isabel" })
        #expect(feed[0].previewSender == "Isabel", "the list preview renames too")
    }

    @Test("Renames are scoped to the handle, not sprayed across senders")
    func renameIsScoped() throws {
        let store = try MessageStore.inMemory()
        try store.upsert(account: Account(id: "mx", kind: .matrix, label: "Matrix",
                                          selfHandle: "@me:x", colorHex: "#4DAB6D"))
        let context = ConnectorContext(store: store, accountID: "mx", kind: .matrix,
                                       onDelivered: { _ in }, onStatus: { _, _ in })

        context.deliver(IncomingMessage(
            externalID: "$a", threadKey: "!r:x", threadTitle: "Chat", participants: [],
            senderName: "ghost_1", senderHandle: "@ghost_1:x",
            sentAt: Date(timeIntervalSince1970: 1000), body: "one"
        ))
        context.deliver(IncomingMessage(
            externalID: "$b", threadKey: "!r:x", threadTitle: "Chat", participants: [],
            senderName: "ghost_2", senderHandle: "@ghost_2:x",
            sentAt: Date(timeIntervalSince1970: 2000), body: "two"
        ))

        try store.updateSenderName(accountID: "mx", handle: "@ghost_1:x", name: "Ana")

        let feed = try store.feed()
        let thread = try #require(try store.conversation(id: feed[0].id))
        #expect(thread.messages.map(\.senderName).sorted() == ["Ana", "ghost_2"])
    }
}

@Suite("Avatar URLs")
struct AvatarURLTests {

    @Test("mxc avatars resolve to small authenticated thumbnails")
    func thumbnails() throws {
        let homeserver = try #require(URL(string: "https://matrix.beeper.com"))
        let url = MatrixConnector.thumbnailURL(for: "mxc://beeper.local/AbC123", homeserver: homeserver)
        let text = try #require(url?.absoluteString)
        #expect(text.contains("/_matrix/client/v1/media/thumbnail/beeper.local/AbC123"))
        #expect(text.contains("width=96"))
        #expect(text.contains("method=crop"))
        #expect(MatrixConnector.thumbnailURL(for: "https://nope", homeserver: homeserver) == nil)
    }
}

@Suite("Media attachments")
struct MediaTests {

    @Test("Encrypted media round-trips through AES-CTR decryption")
    func decryptsEncryptedMedia() throws {
        // Encrypt a known payload the way a Matrix client would, then decrypt
        // through the same path the media loader uses.
        let plaintext = Data("PNGDATA".utf8) + Data((0..<64).map { UInt8($0) })
        let key = Data((0..<32).map { UInt8($0 ^ 0x3C) })
        let iv = Data((0..<16).map { UInt8($0) })          // 8-byte counter zeroed, as Matrix does
        let ciphertext = try SecretStorage.aesCTR(data: plaintext, key: key, iv: iv)

        let k = SecretStorage.encodeBase64(key)
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
        let ivB64 = SecretStorage.encodeBase64(iv)

        let decrypted = MediaDirectory.decryptIfNeeded(ciphertext, key: k, iv: ivB64)
        #expect(decrypted == plaintext)
    }

    @Test("Plaintext media is left untouched")
    func leavesPlaintextAlone() {
        let data = Data("hello".utf8)
        #expect(MediaDirectory.decryptIfNeeded(data, key: nil, iv: nil) == nil)
    }

    @Test("An image attachment is recognised")
    func recognisesImages() {
        let img = Attachment(filename: "a.png", mimeType: "image/png", size: 10, url: "https://x")
        let file = Attachment(filename: "a.pdf", mimeType: "application/pdf", size: 10)
        #expect(img.isImage)
        #expect(!file.isImage)
    }

    @Test("Encrypted media capture carries the key and iv")
    func capturesEncryptionKeys() {
        let a = Attachment(filename: "x.png", mimeType: "image/png", size: 1,
                           url: "https://x", key: "AAAA", iv: "BBBB")
        #expect(a.isEncrypted)
        #expect(!Attachment(filename: "y.png", mimeType: "image/png", size: 1, url: "https://y").isEncrypted)
    }
}

@Suite("Hostile URL input")
struct MatrixHostileURLTests {

    @Test("Malformed mxc avatars never reach the percent-encoded path setter raw")
    func malformedAvatars() throws {
        let homeserver = try #require(URL(string: "https://matrix.example.org"))
        for mxc in ["mxc://example.org/a b", "mxc://example.org/%zz", "mxc://example.org/é#x?y", "mxc://ex ample/id"] {
            let url = try #require(MatrixConnector.thumbnailURL(for: mxc, homeserver: homeserver))
            #expect(url.absoluteString.contains("/_matrix/client/v1/media/thumbnail/"))
        }
    }

    @Test("A raw path with invalid characters yields nil instead of trapping")
    func invalidPath() throws {
        let homeserver = try #require(URL(string: "https://matrix.example.org"))
        #expect(MatrixConnector.buildURL(homeserver: homeserver, encodedPath: "/a b/%zz", query: [:]) == nil)
        #expect(MatrixConnector.buildURL(homeserver: homeserver, encodedPath: "/a#b", query: [:]) == nil)
        #expect(MatrixConnector.buildURL(homeserver: homeserver, encodedPath: "/ok/%41", query: [:]) != nil)
    }
}
