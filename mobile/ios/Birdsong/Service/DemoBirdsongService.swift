import Foundation

/// An in-memory `BirdsongService` with made-up data. It runs the whole app without a
/// Mac, and the unit tests use it. Commands change the data at once and emit the same
/// changes a real replica would.
actor DemoBirdsongService: BirdsongService {
    private var conversationsByID: [String: Conversation]
    private var messagesByConversation: [String: [Message]]
    private var drafts: [Draft]
    private var status: SyncStatus
    private var subscribers: [UUID: AsyncStream<Change>.Continuation] = [:]
    private let latency: Duration
    private let clock: @Sendable () -> Date
    private var nextID = 0
    private var pendingPair: (name: String, mode: SyncMode)?

    /// Every command performed, oldest first. Tests read it.
    private(set) var performed: [Command] = []

    /// - Parameters:
    ///   - now: the moment the demo data is relative to.
    ///   - paired: start as if already paired (true for previews and most tests).
    ///   - latency: a delay added to every call, to show loading states.
    init(now: Date = .now, paired: Bool = true, latency: Duration = .zero, clock: @escaping @Sendable () -> Date = { .now }) {
        let snap = DemoData.make(now: now)
        conversationsByID = Dictionary(uniqueKeysWithValues: snap.conversations.map { ($0.id, $0) })
        messagesByConversation = snap.messages
        drafts = snap.drafts
        self.latency = latency
        self.clock = clock
        status = paired
            ? SyncStatus(connection: .connected, mode: .onServer,
                         mac: PairedMac(id: "mac-demo", name: "Studio Mac", pairedAt: now.addingTimeInterval(-86_400 * 3)),
                         lastSync: now, relayURL: "wss://relay.trybirdsong.org")
            : .unpaired
    }

    // MARK: Reading

    func conversations(_ filter: ConversationFilter, after cursor: PageCursor?, limit: Int) async throws -> Page<Conversation> {
        try await wait()
        let all = conversationsByID.values.filter(filter.includes)
            .sorted { ($0.lastActivity, $0.id) > ($1.lastActivity, $1.id) }
        return Self.page(all, cursor: cursor, limit: limit)
    }

    func conversation(id: String) async throws -> Conversation {
        try await wait()
        guard let c = conversationsByID[id] else { throw BirdsongError.notFound }
        return c
    }

    func messages(in conversationID: String, before cursor: PageCursor?, limit: Int) async throws -> Page<Message> {
        try await wait()
        guard let all = messagesByConversation[conversationID] else { throw BirdsongError.notFound }
        // Newest first for paging, then back to oldest first inside the page.
        let newestFirst = Array(all.reversed())
        let page = Self.page(newestFirst, cursor: cursor, limit: limit)
        return Page(items: page.items.reversed(), next: page.next)
    }

    func search(_ query: String, limit: Int) async throws -> [SearchHit] {
        try await wait()
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return [] }
        var hits: [SearchHit] = []
        for c in conversationsByID.values {
            if c.title.localizedCaseInsensitiveContains(q)
                || c.participants.contains(where: { $0.name.localizedCaseInsensitiveContains(q) }) {
                hits.append(SearchHit(conversation: c, message: nil))
            }
            for m in messagesByConversation[c.id] ?? []
            where m.body.localizedCaseInsensitiveContains(q) || (m.subject?.localizedCaseInsensitiveContains(q) ?? false) {
                hits.append(SearchHit(conversation: c, message: m))
            }
        }
        hits.sort { ($0.message?.sentAt ?? $0.conversation.lastActivity) > ($1.message?.sentAt ?? $1.conversation.lastActivity) }
        return Array(hits.prefix(limit))
    }

    func pendingDrafts() async throws -> [Draft] {
        try await wait()
        return drafts.sorted { $0.createdAt > $1.createdAt }
    }

    // MARK: Commands

    func perform(_ command: Command) async throws {
        try await wait()
        guard status.mac != nil else { throw BirdsongError.notPaired }
        switch command {
        case let .send(conversationID, body, subject):
            let text = body.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { throw BirdsongError.emptyMessage }
            try appendOwnMessage(to: conversationID, body: text, subject: subject)

        case let .approveDraft(id, editedBody):
            guard let i = drafts.firstIndex(where: { $0.id == id }) else { throw BirdsongError.notFound }
            let draft = drafts[i]
            let body = (editedBody ?? draft.body).trimmingCharacters(in: .whitespacesAndNewlines)
            guard !body.isEmpty else { throw BirdsongError.emptyMessage }
            drafts.remove(at: i)
            emit(.draftsChanged(count: drafts.count))
            try appendOwnMessage(to: draft.conversationID, body: body, subject: draft.subject)

        case let .discardDraft(id):
            guard let i = drafts.firstIndex(where: { $0.id == id }) else { throw BirdsongError.notFound }
            drafts.remove(at: i)
            emit(.draftsChanged(count: drafts.count))

        case let .markRead(conversationID):
            try update(conversationID) { $0.unreadCount = 0 }

        case let .setArchived(conversationID, archived):
            try update(conversationID) { $0.isArchived = archived }

        case let .setMuted(conversationID, muted):
            try update(conversationID) { $0.isMuted = muted }
        }
        performed.append(command)
    }

    // MARK: Changes

    func changes() async -> AsyncStream<Change> {
        let (stream, continuation) = AsyncStream<Change>.makeStream(bufferingPolicy: .bufferingNewest(100))
        let id = UUID()
        subscribers[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { await self?.removeSubscriber(id) }
        }
        return stream
    }

    private func removeSubscriber(_ id: UUID) {
        subscribers[id] = nil
    }

    var subscriberCount: Int { subscribers.count }

    // MARK: Sync and pairing

    func syncStatus() async -> SyncStatus { status }

    func pair(code: PairingCode, mode: SyncMode) async throws -> PairingConfirmation {
        try await wait()
        // The demo refuses expired codes, so the error path can be tried by hand.
        guard !code.isExpired(now: clock()) else { throw BirdsongError.codeExpired }
        pendingPair = (code.macName, mode)
        return PairingConfirmation(macName: code.macName, code: "042917")
    }

    func confirmPairing(_ matches: Bool) async throws -> PairedMac? {
        try await wait()
        guard let pending = pendingPair else { throw BirdsongError.notPaired }
        pendingPair = nil
        guard matches else { return nil }
        let mac = PairedMac(id: "mac-demo", name: pending.name, pairedAt: clock())
        status = SyncStatus(connection: .connected, mode: pending.mode, mac: mac, lastSync: clock(),
                            relayURL: "wss://relay.trybirdsong.org")
        emit(.syncStatus(status))
        return mac
    }

    func setSyncMode(_ mode: SyncMode) async throws {
        try await wait()
        guard status.mac != nil else { throw BirdsongError.notPaired }
        status.mode = mode
        status.lastSync = clock()
        emit(.syncStatus(status))
    }

    func setRelayURL(_ url: String?) async throws {
        try await wait()
        status.relayURL = url ?? "wss://relay.trybirdsong.org"
        emit(.syncStatus(status))
    }

    func setDirectOnly(_ on: Bool) async throws {
        try await wait()
        status.directOnly = on
        emit(.syncStatus(status))
    }

    func registerPushToken(_ token: Data) async {}

    func refreshInBackground() async -> Bool { status.mac != nil }

    func setActive(_ active: Bool) async {}

    func unpair() async throws {
        try await wait()
        status = .unpaired
        emit(.syncStatus(status))
    }

    // MARK: Demo controls

    /// Adds a message from someone else, as if it just arrived on the Mac.
    func simulateIncoming(in conversationID: String, body: String) throws {
        guard var c = conversationsByID[conversationID] else { throw BirdsongError.notFound }
        let sender = c.participants.first ?? Person(name: c.title, handle: c.title)
        let msg = Message(id: newID("in"), conversationID: conversationID, sender: sender, isFromMe: false,
                          sentAt: clock(), body: body, subject: c.kind == .email ? "Re: \(c.title)" : nil)
        messagesByConversation[conversationID, default: []].append(msg)
        c.unreadCount += 1
        c.isArchived = false
        c.lastActivity = msg.sentAt
        c.snippet = DemoData.snippet(for: msg, kind: c.kind, isGroup: c.isGroup)
        conversationsByID[conversationID] = c
        emit(.messageAdded(msg))
        emit(.conversationUpdated(c))
    }

    func setConnection(_ state: ConnectionState) {
        status.connection = state
        emit(.syncStatus(status))
    }

    // MARK: Helpers

    private func appendOwnMessage(to conversationID: String, body: String, subject: String?) throws {
        guard var c = conversationsByID[conversationID] else { throw BirdsongError.notFound }
        let isMail = c.kind == .email
        let to = isMail ? c.participants.map(\.handle) : []
        let msg = Message(id: newID("out"), conversationID: conversationID,
                          sender: isMail ? Person(name: "You", handle: "you@example.com") : DemoData.me,
                          isFromMe: true, sentAt: clock(), body: body,
                          subject: isMail ? (subject ?? "Re: \(c.title)") : nil, to: to)
        messagesByConversation[conversationID, default: []].append(msg)
        c.lastActivity = msg.sentAt
        c.snippet = DemoData.snippet(for: msg, kind: c.kind)
        c.unreadCount = 0
        conversationsByID[conversationID] = c
        emit(.messageAdded(msg))
        emit(.conversationUpdated(c))
    }

    private func update(_ id: String, _ change: (inout Conversation) -> Void) throws {
        guard var c = conversationsByID[id] else { throw BirdsongError.notFound }
        change(&c)
        conversationsByID[id] = c
        emit(.conversationUpdated(c))
    }

    private func emit(_ change: Change) {
        for continuation in subscribers.values { continuation.yield(change) }
    }

    private func newID(_ prefix: String) -> String {
        nextID += 1
        return "\(prefix)-\(nextID)"
    }

    private func wait() async throws {
        if latency > .zero { try await Task.sleep(for: latency) }
    }

    private static func page<T: Sendable>(_ all: [T], cursor: PageCursor?, limit: Int) -> Page<T> {
        let start = cursor.flatMap { Int($0.token) } ?? 0
        guard start < all.count, limit > 0 else { return Page(items: [], next: nil) }
        let end = min(start + limit, all.count)
        return Page(items: Array(all[start..<end]), next: end < all.count ? PageCursor(token: String(end)) : nil)
    }
}
