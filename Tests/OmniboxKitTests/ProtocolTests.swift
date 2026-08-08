import Testing
import Foundation
@testable import OmniboxKit

@Suite("IMAP wire format")
struct IMAPTests {

    @Test("Literal size markers are recognised")
    func literalSizes() {
        #expect(IMAPClient.trailingLiteralSize("* 1 FETCH (UID 5 BODY[] {1234}") == 1234)
        #expect(IMAPClient.trailingLiteralSize("* 1 FETCH (BODY[] {12+}") == 12,
                "non-synchronising literals are accepted")
        #expect(IMAPClient.trailingLiteralSize("A001 OK FETCH completed") == nil)
        #expect(IMAPClient.trailingLiteralSize("* SEARCH 1 2 3") == nil)
        #expect(IMAPClient.trailingLiteralSize("* 1 FETCH {notanumber}") == nil)
    }

    @Test("Credentials are quoted safely")
    func quoting() {
        #expect(IMAPClient.quote("simple") == "\"simple\"")
        #expect(IMAPClient.quote("pa\"ss") == "\"pa\\\"ss\"")
        #expect(IMAPClient.quote("back\\slash") == "\"back\\\\slash\"")
    }

    @Test("UID and flags are extracted from FETCH lines")
    func fetchLineFields() {
        let line = "* 7 FETCH (UID 4021 FLAGS (\\Seen \\Answered) BODY[] "
        #expect(IMAPClient.match(#"UID (\d+)"#, in: line, group: 1) == "4021")
        #expect(IMAPClient.match(#"FLAGS \(([^)]*)\)"#, in: line, group: 1) == "\\Seen \\Answered")
    }
}

@Suite("SMTP and outgoing mail")
struct SMTPTests {

    @Test("A leading dot is stuffed so it cannot end DATA early")
    func dotStuffing() {
        let input = Data("line one\r\n.hidden\r\nlast".utf8)
        #expect(String(decoding: SMTPClient.dotStuff(input), as: UTF8.self)
                == "line one\r\n..hidden\r\nlast")
    }

    @Test("Ordinary text passes through untouched")
    func dotStuffingIsMinimal() {
        let input = Data("no dots here\r\nat all".utf8)
        #expect(SMTPClient.dotStuff(input) == input)
    }

    @Test("Replies carry threading headers")
    func replyHeaders() {
        let data = MessageBuilder.reply(
            fromName: "Chang", fromAddress: "me@x.com", to: ["dana@y.com", "omar@y.com"],
            subject: "Re: Budget", body: "sounds good", inReplyTo: "<m2@y.com>",
            references: ["<m1@y.com>", "<m2@y.com>"],
            date: Date(timeIntervalSince1970: 0), messageID: "<new@omnibox.local>"
        )
        let text = String(decoding: data, as: UTF8.self)

        #expect(text.contains("From: Chang <me@x.com>"))
        #expect(text.contains("To: dana@y.com, omar@y.com"))
        #expect(text.contains("Subject: Re: Budget"))
        #expect(text.contains("In-Reply-To: <m2@y.com>"))
        #expect(text.contains("References: <m1@y.com> <m2@y.com>"))
        #expect(text.contains("\r\n\r\nsounds good"), "a blank line separates headers from body")
    }

    @Test("Non-ASCII headers are encoded, not sent raw")
    func encodesHeaders() {
        let data = MessageBuilder.reply(
            fromName: "Zoë Café", fromAddress: "z@x.com", to: ["a@b.com"],
            subject: "Déjà vu", body: "hi", inReplyTo: nil, references: []
        )
        let text = String(decoding: data, as: UTF8.self)
        #expect(text.contains("=?utf-8?B?"))
        #expect(!text.contains("Déjà vu"))
    }

    @Test("Bare LF in a draft becomes CRLF on the wire")
    func normalizesLineEndings() {
        let data = MessageBuilder.reply(
            fromName: "A", fromAddress: "a@x.com", to: ["b@x.com"], subject: "s",
            body: "one\ntwo", inReplyTo: nil, references: []
        )
        #expect(String(decoding: data, as: UTF8.self).hasSuffix("one\r\ntwo"))
    }
}

@Suite("Configuration")
struct ConfigurationTests {

    @Test("A missing config file is written out empty, and round-trips")
    func configRoundTrips() throws {
        let url = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("omnibox-test-\(UUID().uuidString)/config.json")
        defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }

        let loaded = try Configuration.load(from: url)
        #expect(loaded.accounts.isEmpty, "a fresh install starts with no accounts")
        #expect(FileManager.default.fileExists(atPath: url.path))

        // A real account persists and reloads.
        var config = loaded
        config.accounts.append(AccountConfig(
            id: "gmail", kind: .imap, label: "Gmail", address: "me@gmail.com",
            imap: AccountConfig.ServerConfig(host: "imap.gmail.com", user: "me@gmail.com")
        ))
        try config.write(to: url)
        #expect(try Configuration.load(from: url).accounts.map(\.id) == ["gmail"])
    }

    @Test("An IMAP account with no server settings is rejected with a readable message")
    func rejectsIncompleteIMAP() {
        let config = AccountConfig(id: "broken", kind: .imap, label: "Broken", address: "me@x.com")
        #expect(throws: ConnectorError.self) {
            _ = try SyncEngine.makeConnector(for: config)
        }
    }

    @Test("A Matrix account with no homeserver is rejected")
    func rejectsIncompleteMatrix() {
        let config = AccountConfig(id: "broken", kind: .matrix, label: "Broken", address: "@me:x.com")
        #expect(throws: ConnectorError.self) {
            _ = try SyncEngine.makeConnector(for: config)
        }
    }

    @Test("Demo accounts present as the kind they are configured for")
    func demoAccountsPresentCorrectly() {
        #expect(Configuration.demo.accounts[0].accountKind == .email)
        #expect(Configuration.demo.accounts[1].accountKind == .matrix)
        #expect(Configuration.demo.accounts[1].account.selfHandle == "@you:demo.omnibox")
    }
}

@Suite("Demo connector")
struct DemoConnectorTests {

    @Test("Starting a demo account fills the store and reports itself live")
    func demoSeedsTheStore() async throws {
        let store = try MessageStore.inMemory()
        let config = Configuration.demo.accounts[0]
        try store.upsert(account: config.account)

        let connector = DemoConnector(account: config.account, liveInterval: 0)
        let states = StateRecorder()
        let context = ConnectorContext(
            store: store, accountID: config.id, kind: config.accountKind,
            onDelivered: { _ in }, onStatus: { state, _ in states.record(state) }
        )

        await connector.start(context)
        await connector.stop()

        let feed = try store.feed()
        #expect(feed.count == 3, "the seeded mail collapses into three threads")
        #expect(feed.allSatisfy { $0.accountLabel == "Demo Mail" })
        #expect(states.recorded.last == .live)

        // The two-message thread must have grouped, not duplicated.
        let standupItem = feed.first { $0.conversation.title == "Notes from Monday sync" }
        let standup = try #require(standupItem)
        #expect(try store.conversation(id: standup.id)?.messages.count == 2)
    }

    @Test("Restarting a demo account does not duplicate its seeded history")
    func demoSeedIsStableAcrossRestarts() async throws {
        let store = try MessageStore.inMemory()
        let config = Configuration.demo.accounts[0]
        try store.upsert(account: config.account)

        func run() async {
            let connector = DemoConnector(account: config.account, liveInterval: 0)
            let context = ConnectorContext(
                store: store, accountID: config.id, kind: config.accountKind,
                onDelivered: { _ in }, onStatus: { _, _ in }
            )
            await connector.start(context)
            await connector.stop()
        }

        await run()
        let first = try store.feed()
        let firstMessages = try first.reduce(0) {
            try $0 + (store.conversation(id: $1.id)?.messages.count ?? 0)
        }

        await run()
        let second = try store.feed()
        let secondMessages = try second.reduce(0) {
            try $0 + (store.conversation(id: $1.id)?.messages.count ?? 0)
        }

        #expect(second.count == first.count, "a relaunch must not add conversations")
        #expect(secondMessages == firstMessages, "a relaunch must not add messages")
    }

    @Test("Replying through a demo account lands in the same thread")
    func demoReplyThreads() async throws {
        let store = try MessageStore.inMemory()
        let config = Configuration.demo.accounts[1]
        try store.upsert(account: config.account)

        let connector = DemoConnector(account: config.account, liveInterval: 0)
        let context = ConnectorContext(
            store: store, accountID: config.id, kind: config.accountKind,
            onDelivered: { _ in }, onStatus: { _, _ in }
        )
        await connector.start(context)

        let engineeringItem = try store.feed().first { $0.conversation.title == "Engineering" }
        let engineering = try #require(engineeringItem)
        let beforeLookup = try store.conversation(id: engineering.id)
        let beforeThread = try #require(beforeLookup)
        let before = beforeThread.messages.count
        let unreadBefore = beforeThread.conversation.unreadCount

        try await connector.send(to: engineering.conversation, body: "on it")
        let afterLookup = try store.conversation(id: engineering.id)
        let after = try #require(afterLookup)

        #expect(after.messages.count == before + 1)
        #expect(after.messages.last?.body == "on it")
        #expect(after.messages.last?.outbound == true)
        #expect(after.messages.last?.read == true)
        #expect(after.conversation.unreadCount == unreadBefore,
                "sending a reply must not change what is waiting for you")
    }
}

/// Small helper so a @Sendable status callback can be observed from a test.
final class StateRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var states: [ConnectorState] = []

    func record(_ state: ConnectorState) {
        lock.lock(); defer { lock.unlock() }
        states.append(state)
    }

    var recorded: [ConnectorState] {
        lock.lock(); defer { lock.unlock() }
        return states
    }
}
