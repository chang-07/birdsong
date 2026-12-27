import BirdsongCore
import Foundation
import UIKit

/// `BirdsongService` on the Rust core: the local replica (`BirdsongReplica`) and
/// live sync with the Mac (`BirdsongSync`), both from the UniFFI module `BirdsongCore`.
///
/// Every call into Rust is synchronous SQLite or a short sync call, so it runs on a
/// detached task, never on the main actor. Change and status callbacks arrive on
/// Rust threads; one task turns them into `Change` values in order and fans them
/// out to every `changes()` stream. View models are `@MainActor` and hop there
/// themselves when they read the stream.
///
/// Names that exist in both modules (`SyncStatus`, `SyncMode`, `ConversationKind`,
/// …) mean the app's types here; the core's are written `BirdsongCore.X`.
final class FfiBirdsongService: BirdsongService, @unchecked Sendable {
    private let replica: BirdsongReplica
    private let sync: BirdsongSync
    private let fanOut = FanOut()
    private let bridge: ListenerBridge
    private let subscription: Subscription
    private let lock = NSLock()
    /// Conversations that had a queued send at the last command change, so a
    /// delivered or failed send reloads its thread.
    private var sendTargets: Set<String> = []

    /// Opens the replica in Application Support and the sync engine on the Keychain,
    /// and starts sync when a Mac is paired.
    static func open() throws -> FfiBirdsongService {
        var dir = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                              appropriateFor: nil, create: true)
            .appendingPathComponent("Birdsong", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        // The replica is a copy of the Mac's data and can always be synced again.
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? dir.setResourceValues(values)
        let replica = try BirdsongReplica.open(directory: dir.path)
        let sync = try BirdsongSync(replica: replica, keystore: KeychainKeyStore())
        let service = FfiBirdsongService(replica: replica, sync: sync)
        if sync.syncStatus().state != .notPaired { try? sync.start() }
        return service
    }

    private init(replica: BirdsongReplica, sync: BirdsongSync) {
        self.replica = replica
        self.sync = sync
        let (raw, continuation) = AsyncStream<RawEvent>.makeStream(bufferingPolicy: .unbounded)
        bridge = ListenerBridge(continuation: continuation)
        subscription = replica.subscribe(listener: bridge)
        sync.setStatusListener(listener: bridge)
        Task.detached(priority: .utility) { [weak self] in
            for await event in raw {
                guard let self else { return }
                for change in self.translate(event) { self.fanOut.yield(change) }
            }
        }
    }

    deinit {
        subscription.cancel()
        sync.setStatusListener(listener: nil)
        bridge.continuation.finish()
    }

    // MARK: Reading the replica

    func conversations(_ filter: ConversationFilter, after cursor: PageCursor?, limit: Int) async throws -> Page<Conversation> {
        try await io { [replica] in
            let page = try replica.conversations(filter: Self.coreFilter(filter), accountId: nil,
                                                 limit: Self.limit(limit), cursor: cursor?.token)
            return Page(items: page.items.map(Self.conversation), next: page.nextCursor.map(PageCursor.init))
        }
    }

    func conversation(id: String) async throws -> Conversation {
        try await io { [replica] in
            guard let c = try replica.conversation(id: id) else { throw BirdsongError.notFound }
            return Self.conversation(c)
        }
    }

    func messages(in conversationID: String, before cursor: PageCursor?, limit: Int) async throws -> Page<Message> {
        try await io { [replica] in
            let page = try replica.messages(conversationId: conversationID, before: cursor?.token, limit: Self.limit(limit))
            var items = page.messages.map(Self.message)
            if cursor == nil {
                // Sends still on their way show after the newest message.
                items += try replica.queuedCommands(targetId: conversationID).compactMap(Self.pendingMessage)
            }
            let next = page.hasOlder ? page.messages.first.map { PageCursor(token: $0.id) } : nil
            return Page(items: items, next: next)
        }
    }

    func search(_ query: String, limit: Int) async throws -> [SearchHit] {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return [] }
        return try await io { [replica] in
            try replica.search(query: q, limit: Self.limit(limit)).map { hit in
                let conversation = try replica.conversation(id: hit.message.conversationId).map(Self.conversation)
                    ?? Conversation(id: hit.message.conversationId,
                                    source: .guess(isEmail: hit.conversationKind == .email, label: hit.accountLabel),
                                    kind: hit.conversationKind == .email ? .email : .chat,
                                    title: hit.conversationTitle, accountLabel: hit.accountLabel, participants: [],
                                    snippet: "", lastActivity: Self.date(hit.message.sentAt), unreadCount: 0,
                                    isMuted: false, isArchived: false)
                return SearchHit(conversation: conversation, message: Self.message(hit.message))
            }
        }
    }

    func pendingDrafts() async throws -> [Draft] {
        try await io { [replica] in
            let accounts = Dictionary(try replica.accounts().map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
            return try replica.pendingDrafts().map { d in
                let account = accounts[d.accountId]
                let isEmail = account?.kind == .email
                return Draft(id: d.id, conversationID: d.conversationId, conversationTitle: d.conversationTitle,
                             source: .guess(isEmail: isEmail, label: account?.label ?? "", network: d.network),
                             kind: isEmail ? .email : .chat, accountLabel: account?.label ?? "",
                             origin: DraftOrigin(rawValue: d.createdBy) ?? .other, createdAt: Self.date(d.createdAt),
                             body: d.body, subject: d.subject, to: d.to, cc: d.cc)
            }
        }
    }

    // MARK: Commands

    func perform(_ command: Command) async throws {
        try await io { [replica, sync] in
            guard sync.syncStatus().state != .notPaired else { throw BirdsongError.notPaired }
            switch command {
            case let .send(conversationID, body, _):
                let text = body.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !text.isEmpty else { throw BirdsongError.emptyMessage }
                _ = try replica.sendMessage(conversationId: conversationID, body: text)
            case let .approveDraft(id, editedBody):
                if let editedBody, editedBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    throw BirdsongError.emptyMessage
                }
                _ = try replica.approveDraft(draftId: id, body: editedBody)
            case let .discardDraft(id):
                _ = try replica.discardDraft(draftId: id)
            case let .markRead(conversationID):
                _ = try replica.markRead(conversationId: conversationID, read: true)
            case let .setArchived(conversationID, archived):
                _ = try replica.setArchived(conversationId: conversationID, archived: archived)
            case let .setMuted(conversationID, muted):
                _ = try replica.setMuted(conversationId: conversationID, muted: muted)
            }
        }
    }

    // MARK: Changes

    func changes() async -> AsyncStream<Change> {
        fanOut.subscribe()
    }

    // MARK: Sync and pairing

    func syncStatus() async -> SyncStatus {
        (try? await io { [sync] in Self.status(sync.syncStatus()) }) ?? .unpaired
    }

    func pair(code: PairingCode, mode: SyncMode) async throws -> PairingConfirmation {
        if code.isExpired() { throw BirdsongError.codeExpired }
        let name = await MainActor.run { UIDevice.current.name }
        do {
            let check = try await sync.pair(payload: code.payload, deviceName: name, mode: Self.coreMode(mode))
            return PairingConfirmation(macName: check.macName, code: check.confirmationCode)
        } catch {
            throw Self.mapError(error)
        }
    }

    func confirmPairing(_ matches: Bool) async throws -> PairedMac? {
        try await io { [sync] in
            try sync.confirmPairing(matches: matches)
            guard matches else { return nil }
            try sync.start()
            return Self.status(sync.syncStatus()).mac
        }
    }

    func setSyncMode(_ mode: SyncMode) async throws {
        try await io { [sync] in try sync.setMode(mode: Self.coreMode(mode)) }
    }

    func setRelayURL(_ url: String?) async throws {
        try await io { [sync] in try sync.setRelayUrl(url: url) }
    }

    func setDirectOnly(_ on: Bool) async throws {
        try await io { [sync] in try sync.setDirectOnly(on: on) }
    }

    func unpair() async throws {
        do {
            // Tells the Mac when sync runs and can reach it; wipes this iPhone either way.
            _ = try await sync.unpair()
        } catch {
            throw Self.mapError(error)
        }
    }

    func registerPushToken(_ token: Data) async {
        let hex = token.map { String(format: "%02x", $0) }.joined()
        _ = try? await io { [sync] in try sync.registerPushToken(token: hex) }
    }

    func refreshInBackground() async -> Bool {
        guard await syncStatus().mac != nil else { return false }
        do {
            return try await sync.syncNow(timeoutMs: 25_000)
        } catch {
            return false
        }
    }

    func setActive(_ active: Bool) async {
        guard active else { return }
        // After a suspension the relay connection is gone; reconnect now instead of
        // waiting for the transport's backoff.
        _ = try? await io { [sync] in
            guard sync.syncStatus().state != .notPaired, sync.syncStatus().state != .awaitingConfirmation else { return }
            sync.stop()
            try sync.start()
        }
    }

    // MARK: Translation of core changes

    private func translate(_ event: RawEvent) -> [Change] {
        switch event {
        case let .status(status):
            return [.syncStatus(Self.status(status))]
        case let .store(changes):
            var out: [Change] = []
            for change in changes {
                do {
                    out += try translate(change)
                } catch {
                    // A read failed (the replica is busy or was just wiped): reload instead.
                    out.append(.reloadAll)
                }
            }
            return out
        }
    }

    private func translate(_ change: StoreChange) throws -> [Change] {
        switch change {
        case let .conversations(ids):
            return try ids.map { id in
                try replica.conversation(id: id).map { .conversationUpdated(Self.conversation($0)) } ?? .conversationRemoved(id: id)
            }
        case let .messages(conversationId):
            return [.threadChanged(conversationID: conversationId)]
        case .drafts:
            return [.draftsChanged(count: try replica.pendingDrafts().count)]
        case .commands:
            let targets = Set(try replica.queuedCommands(targetId: nil).compactMap { q -> String? in
                if case let .sendMessage(conversationId, _) = q.command { return conversationId }
                return nil
            })
            let touched = lock.withLock {
                let union = sendTargets.union(targets)
                sendTargets = targets
                return union
            }
            return touched.sorted().map { .threadChanged(conversationID: $0) } + [.syncStatus(Self.status(sync.syncStatus()))]
        case .all:
            return [.reloadAll, .draftsChanged(count: try replica.pendingDrafts().count)]
        }
    }

    // MARK: Mapping

    private static func date(_ ms: Int64) -> Date { Date(timeIntervalSince1970: TimeInterval(ms) / 1000) }

    private static func limit(_ n: Int) -> UInt32 { UInt32(clamping: max(1, n)) }

    private static func coreFilter(_ f: ConversationFilter) -> BirdsongCore.ConversationFilter {
        switch f {
        case .inbox: .inbox
        case .unread: .unread
        case .archived: .archived
        }
    }

    private static func coreMode(_ m: SyncMode) -> BirdsongCore.SyncMode {
        switch m {
        case .onServer: .relay
        case .peerToPeer: .peerToPeer
        }
    }

    static func conversation(_ s: ConversationSummary) -> Conversation {
        let isEmail = s.kind == .email
        let snippet = s.previewOutbound ? "You: \(s.preview)"
            : (s.participants.count > 1 && !s.previewSender.isEmpty ? "\(s.previewSender): \(s.preview)" : s.preview)
        return Conversation(id: s.id, source: .guess(isEmail: isEmail, label: s.accountLabel),
                            kind: isEmail ? .email : .chat, title: s.title, accountLabel: s.accountLabel,
                            participants: s.participants.map { Person(name: $0, handle: $0) },
                            snippet: snippet, lastActivity: date(s.lastActivity), unreadCount: Int(s.unreadCount),
                            isMuted: s.muted, isArchived: s.archived)
    }

    static func message(_ m: MessageItem) -> Message {
        Message(id: m.id, conversationID: m.conversationId, sender: Person(name: m.senderName, handle: m.senderHandle),
                isFromMe: m.outbound, sentAt: date(m.sentAt), body: Self.body(m), subject: m.subject)
    }

    /// Attachments are metadata only in v1: list them under the text.
    private static func body(_ m: MessageItem) -> String {
        guard !m.attachments.isEmpty else { return m.body }
        let files = m.attachments.map { "📎 \($0.filename) (\(ByteCountFormatter.string(fromByteCount: $0.size, countStyle: .file)))" }
        return ([m.body] + files).filter { !$0.isEmpty }.joined(separator: "\n")
    }

    static func pendingMessage(_ q: QueuedCommand) -> Message? {
        guard case let .sendMessage(conversationId, body) = q.command else { return nil }
        return Message(id: q.id, conversationID: conversationId, sender: Person(name: "You", handle: ""),
                       isFromMe: true, sentAt: date(q.createdAt), body: body,
                       delivery: q.status == .failed ? .failed : .pending,
                       deliveryNote: q.status == .failed ? q.error : nil)
    }

    static func status(_ s: BirdsongCore.SyncStatus) -> SyncStatus {
        let connection: ConnectionState = switch s.state {
        case .notPaired, .awaitingConfirmation: .notPaired
        case .stopped, .offline: .offline
        case .connecting: .connecting
        case .online: .connected
        }
        let paired = s.state != .notPaired && s.state != .awaitingConfirmation
        let mac = paired ? s.macName.map { PairedMac(id: s.macId ?? "", name: $0, pairedAt: date(s.pairedAt ?? 0)) } : nil
        let mode: SyncMode = s.mode == .peerToPeer ? .peerToPeer : .onServer
        return SyncStatus(connection: connection, mode: mac == nil ? nil : mode, mac: mac,
                          lastSync: s.lastSync.map(date), relayURL: s.relayUrl,
                          pendingCommands: Int(s.pendingCommands), lastError: s.lastError,
                          directOnly: s.directOnly)
    }

    static func mapError(_ error: Error) -> Error {
        guard let e = error as? MobileError else { return error }
        switch e {
        case .NotFound: return BirdsongError.notFound
        case .NotPaired: return BirdsongError.notPaired
        case let .Unavailable(message): return BirdsongError.unavailable(message)
        case let .Invalid(message) where message.contains("expired"): return BirdsongError.codeExpired
        case let .Invalid(message): return BirdsongError.syncFailed(message)
        case let .Sync(message):
            if message.contains("did not answer") {
                return BirdsongError.syncFailed("Your Mac did not answer. Check that Birdsong is open on the Mac and shows the code, then try again.")
            }
            return BirdsongError.syncFailed(message)
        case let .Store(message), let .Keychain(message): return BirdsongError.syncFailed(message)
        }
    }

    /// Runs `body` off the main actor and maps core errors to `BirdsongError`.
    private func io<T: Sendable>(_ body: @escaping @Sendable () throws -> T) async throws -> T {
        do {
            return try await Task.detached(priority: .userInitiated) { try body() }.value
        } catch {
            throw Self.mapError(error)
        }
    }
}

/// What the Rust callbacks deliver, in order.
private enum RawEvent: Sendable {
    case store([StoreChange])
    case status(BirdsongCore.SyncStatus)
}

/// Receives the core's callbacks on Rust threads. It only queues them; it must not block.
private final class ListenerBridge: ChangeListener, SyncStatusListener, @unchecked Sendable {
    let continuation: AsyncStream<RawEvent>.Continuation

    init(continuation: AsyncStream<RawEvent>.Continuation) {
        self.continuation = continuation
    }

    func onChange(changes: [StoreChange]) {
        continuation.yield(.store(changes))
    }

    func onStatus(status: BirdsongCore.SyncStatus) {
        continuation.yield(.status(status))
    }
}

/// Fans one sequence of changes out to every `changes()` stream.
private final class FanOut: @unchecked Sendable {
    private let lock = NSLock()
    private var continuations: [UUID: AsyncStream<Change>.Continuation] = [:]

    func subscribe() -> AsyncStream<Change> {
        let (stream, continuation) = AsyncStream<Change>.makeStream(bufferingPolicy: .bufferingNewest(200))
        let id = UUID()
        lock.withLock { continuations[id] = continuation }
        continuation.onTermination = { [weak self] _ in
            guard let self else { return }
            self.lock.withLock { _ = self.continuations.removeValue(forKey: id) }
        }
        return stream
    }

    func yield(_ change: Change) {
        let all = lock.withLock { Array(continuations.values) }
        for c in all { c.yield(change) }
    }
}
