import Foundation

public enum OutboxStatus: String, Sendable, Codable {
    case pending    // agent drafted it; waiting for a human
    case approved   // human approved; about to dispatch
    case sent       // delivered to the connector
    case rejected   // human declined
    case failed     // dispatch threw
}

public struct MailEnvelope: Codable, Sendable, Hashable {
    public var to: [String]
    public var cc: [String]
    public var subject: String
    public var inReplyTo: String?
    public var references: [String]

    public init(to: [String], cc: [String] = [], subject: String, inReplyTo: String? = nil, references: [String] = []) {
        self.to = to
        self.cc = cc
        self.subject = subject
        self.inReplyTo = inReplyTo
        self.references = references
    }
}

public struct OutboxItem: Identifiable, Sendable, Hashable {
    public let id: String
    public let accountID: String
    public let conversationID: String
    public let conversationExternalID: String
    public let conversationTitle: String
    public let network: String?
    public let body: String
    public let status: OutboxStatus
    public let createdBy: String
    public let createdAt: Date
    public let approvedAt: Date?
    public let sentAt: Date?
    public let error: String?
    public let envelope: MailEnvelope?
}

public extension MessageStore {
    /// Queue a draft the agent wants to send. Always lands as `pending`.
    @discardableResult
    func enqueueDraft(
        accountID: String, conversationID: String, conversationExternalID: String,
        conversationTitle: String = "", network: String? = nil,
        body: String, createdBy: String = "agent", envelope: MailEnvelope? = nil,
        id: String = UUID().uuidString
    ) throws -> OutboxItem {
        let env = try envelope.map { String(decoding: try JSONEncoder().encode($0), as: UTF8.self) }
        try withLock {
            try db.run(
                """
                INSERT INTO outbox (id, account_id, conversation_id, conversation_external_id,
                  conversation_title, network, body, status, created_by, created_at, envelope)
                VALUES (?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?)
                """,
                [.text(id), .text(accountID), .text(conversationID), .text(conversationExternalID),
                 .text(conversationTitle), network.map { .text($0) } ?? .null, .text(body),
                 .text(createdBy), .int(Date().millis), env.map { .text($0) } ?? .null]
            )
        }
        audit(actor: createdBy, action: "draft", detail: "\(network ?? "?"):\(conversationTitle)")
        return try outboxItem(id: id)!
    }

    func outbox(status: OutboxStatus? = nil) throws -> [OutboxItem] {
        try withLock {
            let rows: [Row]
            if let status {
                rows = try db.query("SELECT * FROM outbox WHERE status = ? ORDER BY created_at DESC", [.text(status.rawValue)])
            } else {
                rows = try db.query("SELECT * FROM outbox ORDER BY created_at DESC", [])
            }
            return rows.map(Self.outboxRow)
        }
    }

    func outboxItem(id: String) throws -> OutboxItem? {
        try withLock {
            try db.query("SELECT * FROM outbox WHERE id = ?", [.text(id)]).first.map(Self.outboxRow)
        }
    }

    func setOutboxStatus(id: String, _ status: OutboxStatus, error: String? = nil) throws {
        let now = Date().millis
        try withLock {
            switch status {
            case .approved:
                try db.run("UPDATE outbox SET status = 'approved', approved_at = ? WHERE id = ?", [.int(now), .text(id)])
            case .sent:
                try db.run("UPDATE outbox SET status = 'sent', sent_at = ? WHERE id = ?", [.int(now), .text(id)])
            case .failed:
                try db.run("UPDATE outbox SET status = 'failed', error = ? WHERE id = ?", [error.map { .text($0) } ?? .null, .text(id)])
            default:
                try db.run("UPDATE outbox SET status = ? WHERE id = ?", [.text(status.rawValue), .text(id)])
            }
        }
    }

    func setOutboxBody(id: String, _ body: String) throws {
        try withLock {
            try db.run("UPDATE outbox SET body = ? WHERE id = ? AND status = 'pending'", [.text(body), .text(id)])
        }
    }

    func audit(actor: String, action: String, detail: String? = nil) {
        _ = try? withLock {
            try db.run("INSERT INTO audit_log (ts, actor, action, detail) VALUES (?, ?, ?, ?)",
                       [.int(Date().millis), .text(actor), .text(action), detail.map { .text($0) } ?? .null])
        }
    }

    private static func outboxRow(_ r: Row) -> OutboxItem {
        OutboxItem(
            id: r.string("id"),
            accountID: r.string("account_id"),
            conversationID: r.string("conversation_id"),
            conversationExternalID: r.string("conversation_external_id"),
            conversationTitle: r.string("conversation_title"),
            network: r.optionalString("network"),
            body: r.string("body"),
            status: OutboxStatus(rawValue: r.string("status")) ?? .pending,
            createdBy: r.string("created_by"),
            createdAt: Date(millis: r.int("created_at")),
            approvedAt: r.int("approved_at") == 0 ? nil : Date(millis: r.int("approved_at")),
            sentAt: r.int("sent_at") == 0 ? nil : Date(millis: r.int("sent_at")),
            error: r.optionalString("error"),
            envelope: r.optionalString("envelope").flatMap {
                try? JSONDecoder().decode(MailEnvelope.self, from: Data($0.utf8))
            }
        )
    }
}
