import Foundation

/// The domain model shared by every connector. The whole point of Omnibox is
/// that an email and a Matrix room message collapse into the same three shapes.

public enum AccountKind: String, Codable, Sendable, CaseIterable {
    case email
    case matrix
}

public struct Account: Identifiable, Hashable, Codable, Sendable {
    public let id: String
    public let kind: AccountKind
    public let label: String
    /// The address that identifies "me": an email address, or @user:server.
    public let selfHandle: String
    /// Hex colour used for the source chip in the unified list.
    public let colorHex: String

    public init(id: String, kind: AccountKind, label: String, selfHandle: String, colorHex: String) {
        self.id = id
        self.kind = kind
        self.label = label
        self.selfHandle = selfHandle
        self.colorHex = colorHex
    }
}

public struct Conversation: Identifiable, Hashable, Sendable {
    public let id: String
    public let accountID: String
    public let kind: AccountKind
    /// Connector-native key: an RFC 5322 thread root, or a Matrix room id.
    public let externalID: String
    public let title: String
    public let participants: [String]
    public let lastActivity: Date
    public let unreadCount: Int
    public let archived: Bool
    public let muted: Bool
}

public struct Attachment: Hashable, Codable, Sendable {
    public let filename: String
    public let mimeType: String
    public let size: Int
    /// Where the file can be fetched, when the protocol exposes one.
    /// Optional so rows written before this existed still decode.
    public var url: String?
    /// For end-to-end encrypted media: the base64url AES-256-CTR key and the
    /// base64 IV from the event's `file` object. Nil for plaintext media.
    public var key: String?
    public var iv: String?

    public var isImage: Bool { mimeType.hasPrefix("image/") }
    public var isEncrypted: Bool { key != nil && iv != nil }

    public init(
        filename: String, mimeType: String, size: Int,
        url: String? = nil, key: String? = nil, iv: String? = nil
    ) {
        self.filename = filename
        self.mimeType = mimeType
        self.size = size
        self.url = url
        self.key = key
        self.iv = iv
    }
}

public struct Message: Identifiable, Hashable, Sendable {
    public let id: String
    public let conversationID: String
    public let accountID: String
    public let externalID: String
    public let senderName: String
    public let senderHandle: String
    public let sentAt: Date
    public let subject: String?
    public let body: String
    public let outbound: Bool
    public let read: Bool
    public let attachments: [Attachment]
    public var html: String? = nil
    public var reactions: [String] = []
}

/// What a connector hands to the store. Ids and threading are resolved for it.
public struct IncomingMessage: Sendable {
    /// Stable per-account id: a Message-ID header, or a Matrix event id.
    public var externalID: String
    /// Connector-native conversation key.
    public var threadKey: String
    public var threadTitle: String
    public var participants: [String]
    public var senderName: String
    public var senderHandle: String
    public var sentAt: Date
    public var subject: String?
    public var body: String
    public var outbound: Bool
    public var read: Bool
    public var attachments: [Attachment]
    public var html: String?

    public init(
        externalID: String, threadKey: String, threadTitle: String, participants: [String],
        senderName: String, senderHandle: String, sentAt: Date, subject: String? = nil,
        body: String, outbound: Bool = false, read: Bool = false, attachments: [Attachment] = [],
        html: String? = nil
    ) {
        self.html = html
        self.externalID = externalID
        self.threadKey = threadKey
        self.threadTitle = threadTitle
        self.participants = participants
        self.senderName = senderName
        self.senderHandle = senderHandle
        self.sentAt = sentAt
        self.subject = subject
        self.body = body
        self.outbound = outbound
        self.read = read
        self.attachments = attachments
    }
}

/// A row in the unified inbox: a conversation plus the account styling and
/// preview text the list needs to render it.
public struct FeedItem: Identifiable, Hashable, Sendable {
    public let conversation: Conversation
    public let accountLabel: String
    public let accountColorHex: String
    public let preview: String
    public let previewSender: String
    public var lastOutbound: Bool = false

    public var id: String { conversation.id }
}

public struct SearchHit: Identifiable, Hashable, Sendable {
    public let message: Message
    public let conversationTitle: String
    public let accountLabel: String
    public let accountColorHex: String
    public var conversationExternalID: String = ""
    public var conversationKind: AccountKind = .email

    public var id: String { message.id }
}

public struct InboxCounts: Sendable, Equatable {
    public var total: Int
    public var unread: Int

    public init(total: Int = 0, unread: Int = 0) {
        self.total = total
        self.unread = unread
    }
}

public enum FeedFilter: String, Sendable, CaseIterable {
    case all
    case unread
    case archived
}

public struct FeedQuery: Sendable {
    public var filter: FeedFilter
    public var accountID: String?
    public var limit: Int

    public init(filter: FeedFilter = .all, accountID: String? = nil, limit: Int = 200) {
        self.filter = filter
        self.accountID = accountID
        self.limit = limit
    }
}
