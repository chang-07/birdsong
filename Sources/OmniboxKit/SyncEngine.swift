import Foundation
import Observation

public struct AccountStatus: Identifiable, Sendable, Equatable {
    public let account: Account
    public var state: ConnectorState
    public var detail: String?

    public var id: String { account.id }
}

/// Owns every connector, funnels their messages into one store, and publishes
/// a single stream of change notifications for the interface.
@MainActor
@Observable
public final class SyncEngine {
    public private(set) var statuses: [AccountStatus] = []
    /// Bumped whenever anything lands or changes, so views can re-query.
    public private(set) var revision: Int = 0
    /// The conversation of the most recent inbound message, for notifications.
    public private(set) var lastDeliveredConversationID: String?

    public let store: MessageStore
    private var connectors: [String: any Connector] = [:]

    /// The agent send gate. Drafts queue here; a human approves; only then does
    /// the engine dispatch through the matching connector. Discord is blocked
    /// by default (its bridge is a user account and automated sends risk a ban).
    @ObservationIgnored
    public private(set) lazy var outbox: OutboxService = OutboxService(store: store) { item in
        try await OutboxDispatcher.dispatch(item, beeper: BeeperClient.fromKeychain())
    }

    public init(store: MessageStore) {
        self.store = store
    }

    @discardableResult
    public func register(_ config: AccountConfig) throws -> any Connector {
        let connector = try Self.makeConnector(for: config)
        connectors[connector.account.id] = connector
        try store.upsert(account: connector.account)
        statuses.append(AccountStatus(account: connector.account, state: .idle, detail: nil))
        return connector
    }

    /// Register and start a single account, so adding one through the
    /// interface does not require relaunching the app.
    public func addAndStart(_ config: AccountConfig) async throws {
        let connector = try register(config)
        await connector.start(makeContext(for: connector))
    }

    /// Stop an account and forget everything it delivered.
    public func removeAccount(id: String) async {
        if let connector = connectors.removeValue(forKey: id) {
            await connector.stop()
        }
        statuses.removeAll { $0.account.id == id }
        try? store.deleteAccount(id: id)
        Keychain.deleteAll(accountID: id)
        touch()
    }

    /// Pure factory — deliberately not actor-isolated so configuration can be
    /// validated without hopping to the main actor.
    public nonisolated static func makeConnector(for config: AccountConfig) throws -> any Connector {
        switch config.kind {
        case .demo:
            return DemoConnector(account: config.account, liveInterval: config.liveInterval ?? 45)
        case .imap:
            guard let imap = config.imap else {
                throw ConnectorError("account \"\(config.label)\" is missing its imap settings")
            }
            return IMAPConnector(account: config.account, imap: imap, smtp: config.smtp,
                                 mailbox: config.mailbox ?? "INBOX", backfill: config.backfill ?? 150,
                                 displayName: config.displayName ?? config.label,
                                 credentials: CredentialResolver(config: config))
        case .matrix:
            guard let homeserver = config.homeserver, let url = URL(string: homeserver) else {
                throw ConnectorError("account \"\(config.label)\" is missing a valid homeserver URL")
            }
            return MatrixConnector(account: config.account, homeserver: url, accountID: config.id)
        case .beeper:
            guard let client = BeeperClient.fromKeychain() else {
                throw ConnectorError("Beeper account \"\(config.label)\" has no token in the keychain (service beeper-desktop-api)")
            }
            return BeeperConnector(account: config.account, client: client)
        case .imessage:
            return IMessageConnector(account: config.account)
        }
    }

    public func startAll() async {
        await withTaskGroup(of: Void.self) { group in
            for connector in connectors.values {
                group.addTask { [weak self] in
                    guard let self else { return }
                    let context = await self.makeContext(for: connector)
                    await connector.start(context)
                }
            }
        }
    }

    private func makeContext(for connector: any Connector) -> ConnectorContext {
        let accountID = connector.account.id
        return ConnectorContext(
            store: store,
            accountID: accountID,
            kind: connector.account.kind,
            onDelivered: { [weak self] conversationID in
                Task { @MainActor in self?.noteDelivery(conversationID) }
            },
            onStatus: { [weak self] state, detail in
                Task { @MainActor in self?.setStatus(accountID: accountID, state: state, detail: detail) }
            }
        )
    }

    public private(set) var changedConversations: Set<String>? = nil
    private var pendingChanges: Set<String> = []
    private var flushTask: Task<Void, Never>?

    private func noteDelivery(_ conversationID: String) {
        lastDeliveredConversationID = conversationID
        pendingChanges.insert(conversationID)
        guard flushTask == nil else { return }
        flushTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(250))
            guard let self else { return }
            changedConversations = pendingChanges
            pendingChanges = []
            flushTask = nil
            revision &+= 1
        }
    }

    private func setStatus(accountID: String, state: ConnectorState, detail: String?) {
        guard let index = statuses.firstIndex(where: { $0.account.id == accountID }) else { return }
        statuses[index].state = state
        statuses[index].detail = detail
    }

    /// Nudge every view to re-query after a local mutation.
    public func touch() {
        changedConversations = nil
        revision &+= 1
    }

    public func send(conversationID: String, body: String) async throws {
        guard let found = try store.conversation(id: conversationID) else {
            throw ConnectorError("that conversation no longer exists")
        }
        guard let connector = connectors[found.conversation.accountID] else {
            throw ConnectorError("no connector is running for this account")
        }
        try await connector.send(to: found.conversation, body: body)
        touch()
    }

    /// Mark read locally first so the interface never waits on the network,
    /// then push a receipt upstream where the protocol has one.
    public func markRead(conversationID: String, read: Bool) async {
        guard let found = try? store.conversation(id: conversationID) else { return }
        try? store.markRead(conversationID: conversationID, read: read)
        touch()
        if read, let connector = connectors[found.conversation.accountID] {
            await connector.markRead(found.conversation)
        }
    }

    public func setArchived(conversationID: String, archived: Bool) {
        try? store.setArchived(conversationID: conversationID, archived: archived)
        touch()
    }

    public func setMuted(conversationID: String, muted: Bool) {
        try? store.setMuted(conversationID: conversationID, muted: muted)
        touch()
    }

    /// Import Matrix room keys into an account, returning imported/total.
    public func importRoomKeys(
        accountID: String, fileContents: String, passphrase: String
    ) async throws -> (Int, Int) {
        guard let connector = connectors[accountID] as? MatrixConnector else {
            throw ConnectorError("that is not a Matrix account")
        }
        let result = try await connector.importRoomKeys(
            fileContents: fileContents, passphrase: passphrase
        )
        touch()
        return result
    }

    /// Restore a Matrix account's keys from its recovery code.
    public func restoreFromRecovery(accountID: String, recoveryInput: String) async throws -> (Int, Int) {
        guard let connector = connectors[accountID] as? MatrixConnector else {
            throw ConnectorError("that is not a Matrix account")
        }
        let result = try await connector.restoreFromRecovery(recoveryInput)
        touch()
        return result
    }

    public func stopAll() async {
        for connector in connectors.values {
            await connector.stop()
        }
    }
}
