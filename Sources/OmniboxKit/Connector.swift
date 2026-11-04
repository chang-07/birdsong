import Foundation

public enum ConnectorState: String, Sendable, Equatable {
    case idle
    case connecting
    case live
    case error
}

/// Everything a connector is allowed to do to the rest of the app: persist a
/// message, report its health, and read/write its own sync cursor.
public struct ConnectorContext: Sendable {
    public let store: MessageStore
    public let accountID: String
    public let kind: AccountKind
    private let onDelivered: @Sendable (String) -> Void
    private let onStatus: @Sendable (ConnectorState, String?) -> Void

    public init(
        store: MessageStore,
        accountID: String,
        kind: AccountKind,
        onDelivered: @escaping @Sendable (String) -> Void,
        onStatus: @escaping @Sendable (ConnectorState, String?) -> Void
    ) {
        self.store = store
        self.accountID = accountID
        self.kind = kind
        self.onDelivered = onDelivered
        self.onStatus = onStatus
    }

    /// Persist a message and notify the UI. Returns true if it was new.
    @discardableResult
    public func deliver(_ message: IncomingMessage) -> Bool {
        do {
            guard let conversationID = try store.ingest(accountID: accountID, kind: kind, message: message) else {
                return false
            }
            onDelivered(conversationID)
            return true
        } catch {
            onStatus(.error, "could not save message: \(error)")
            return false
        }
    }

    /// Apply an edit to a message already stored.
    public func amend(externalID: String, body: String) {
        if let conversationID = try? store.amendMessage(
            accountID: accountID, externalID: externalID, body: body
        ) {
            onDelivered(conversationID)
        }
    }

    public func react(externalID: String, reactions: [String]) {
        if let conversationID = try? store.setReactions(
            accountID: accountID, externalID: externalID, reactions: reactions
        ) {
            onDelivered(conversationID)
        }
    }

    /// Remove a message that was redacted upstream.
    public func redact(externalID: String) {
        if let conversationID = try? store.removeMessage(
            accountID: accountID, externalID: externalID
        ) {
            onDelivered(conversationID)
        }
    }

    /// Nudge the interface to re-query without delivering anything — for
    /// changes like sender renames that touch many rows at once.
    public func poke() {
        onDelivered("")
    }

    /// Rename a conversation whose title changed upstream.
    public func rename(threadKey: String, title: String) {
        try? store.renameConversation(accountID: accountID, externalID: threadKey, title: title)
    }

    public func status(_ state: ConnectorState, _ detail: String? = nil) {
        onStatus(state, detail)
    }

    public func cursor(_ key: String) -> String? {
        try? store.syncState(accountID: accountID, key: key)
    }

    public func setCursor(_ key: String, _ value: String) {
        try? store.setSyncState(accountID: accountID, key: key, value: value)
    }
}

public protocol Connector: Sendable {
    var account: Account { get }
    /// Connect, backfill recent history, then stay live.
    func start(_ context: ConnectorContext) async
    func stop() async
    /// Send a reply into an existing conversation.
    func send(to conversation: Conversation, body: String) async throws
    /// Push a read receipt back to the origin service, where one exists.
    func markRead(_ conversation: Conversation) async
}

public extension Connector {
    func markRead(_ conversation: Conversation) async {}
}

public struct ConnectorError: LocalizedError {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}
