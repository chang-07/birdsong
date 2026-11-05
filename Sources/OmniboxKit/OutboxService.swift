import Foundation

/// The agent's only send path. The agent drafts; a human approves; only then
/// does a draft reach a connector. The gate lives here, in code, not in any
/// prompt — a message that tricks the agent into drafting still cannot send
/// itself. A per-network block list stops sends on networks that must never be
/// automated (Discord, whose bridge is a user account and risks a ban).
public actor OutboxService {
    public struct Policy: Sendable {
        /// Networks that may never be dispatched, matched case-insensitively.
        public var blockedNetworks: Set<String>
        /// If true, `draft` auto-approves and dispatches — only for tests.
        public var autoApprove: Bool
        public init(blockedNetworks: Set<String> = ["discord"], autoApprove: Bool = false) {
            self.blockedNetworks = Set(blockedNetworks.map { $0.lowercased() })
            self.autoApprove = autoApprove
        }
    }

    public enum OutboxError: LocalizedError {
        case notFound(String)
        case notPending(String, OutboxStatus)
        case networkBlocked(String)
        public var errorDescription: String? {
            switch self {
            case .notFound(let id): return "no outbox item \(id)"
            case .notPending(let id, let s): return "outbox item \(id) is \(s.rawValue), not pending"
            case .networkBlocked(let n): return "sending on \(n) is blocked by policy"
            }
        }
    }

    let store: MessageStore
    public var policy: Policy
    /// Dispatch an approved item. Supplied by the caller (the SyncEngine wires
    /// it to the matching connector; tests wire a stub).
    let dispatch: @Sendable (_ item: OutboxItem) async throws -> Void

    public init(
        store: MessageStore,
        policy: Policy = .init(),
        dispatch: @escaping @Sendable (OutboxItem) async throws -> Void
    ) {
        self.store = store
        self.policy = policy
        self.dispatch = dispatch
    }

    /// Agent entry point. Records a pending draft. In test (`autoApprove`) it
    /// also dispatches, so the full path can be exercised without a human.
    @discardableResult
    public func draft(
        accountID: String, conversationID: String, conversationExternalID: String,
        conversationTitle: String = "", network: String? = nil,
        body: String, createdBy: String = "agent", envelope: MailEnvelope? = nil
    ) async throws -> OutboxItem {
        let item = try store.enqueueDraft(
            accountID: accountID, conversationID: conversationID,
            conversationExternalID: conversationExternalID, conversationTitle: conversationTitle,
            network: network, body: body, createdBy: createdBy, envelope: envelope
        )
        if policy.autoApprove { return try await approve(id: item.id, approver: "test-auto") }
        return item
    }

    /// Human approval → dispatch. Rejects a blocked network before sending.
    @discardableResult
    public func approve(id: String, approver: String = "user") async throws -> OutboxItem {
        guard let item = try store.outboxItem(id: id) else { throw OutboxError.notFound(id) }
        guard item.status == .pending else { throw OutboxError.notPending(id, item.status) }
        if let net = item.network?.lowercased(), policy.blockedNetworks.contains(net) {
            try store.setOutboxStatus(id: id, .failed, error: "network \(net) blocked by policy")
            store.audit(actor: approver, action: "send-blocked", detail: net)
            throw OutboxError.networkBlocked(net)
        }
        try store.setOutboxStatus(id: id, .approved)
        do {
            try await dispatch(item)
            try store.setOutboxStatus(id: id, .sent)
            store.audit(actor: approver, action: "send", detail: "\(item.network ?? "?"):\(item.conversationTitle)")
        } catch {
            try store.setOutboxStatus(id: id, .failed, error: "\(error.localizedDescription)")
            store.audit(actor: approver, action: "send-failed", detail: "\(error.localizedDescription)")
            throw error
        }
        return try store.outboxItem(id: id)!
    }

    public func reject(id: String, approver: String = "user") throws {
        guard let item = try store.outboxItem(id: id) else { throw OutboxError.notFound(id) }
        guard item.status == .pending else { throw OutboxError.notPending(id, item.status) }
        try store.setOutboxStatus(id: id, .rejected)
        store.audit(actor: approver, action: "reject", detail: item.conversationTitle)
    }

    public func edit(id: String, body: String, editor: String = "user") throws {
        guard let item = try store.outboxItem(id: id) else { throw OutboxError.notFound(id) }
        guard item.status == .pending else { throw OutboxError.notPending(id, item.status) }
        try store.setOutboxBody(id: id, body)
        store.audit(actor: editor, action: "edit", detail: item.conversationTitle)
    }

    public func pending() throws -> [OutboxItem] { try store.outbox(status: .pending) }
    public func all() throws -> [OutboxItem] { try store.outbox() }
}
