import Foundation

// Value types shared by the app and every `BirdsongService` implementation.
// They mirror the Mac's store (`birdsong_core`) closely enough that the UniFFI
// records can be mapped to them one to one.

/// The network a conversation comes from. The Mac reads all of them; the phone shows a replica.
enum Source: String, CaseIterable, Codable, Sendable, Hashable {
    case iMessage = "imessage"
    case sms
    case whatsApp = "whatsapp"
    case mail
    case slack
    case telegram
    case teams
    case googleChat = "googlechat"
    case matrix
    case beeper
    case signal
    case instagram

    var displayName: String {
        switch self {
        case .iMessage: "iMessage"
        case .sms: "SMS"
        case .whatsApp: "WhatsApp"
        case .mail: "Mail"
        case .slack: "Slack"
        case .telegram: "Telegram"
        case .teams: "Teams"
        case .googleChat: "Google Chat"
        case .matrix: "Matrix"
        case .beeper: "Beeper"
        case .signal: "Signal"
        case .instagram: "Instagram"
        }
    }

    /// The brand-like color the Mac uses for the source badge (`crates/app/src/sources.rs`).
    var colorHex: UInt32 {
        switch self {
        case .iMessage: 0x34C759
        case .sms: 0x30B94D
        case .whatsApp: 0x25D366
        case .mail: 0x0B7499
        case .slack: 0x4A154B
        case .telegram: 0x2AABEE
        case .teams: 0x5B5FC7
        case .googleChat: 0x1E8E3E
        case .matrix: 0x0DBD8B
        case .beeper: 0x7B61FF
        case .signal: 0x3A76F0
        case .instagram: 0xE1306C
        }
    }

    /// Short text on the badge, as on the Mac.
    var glyph: String {
        switch self {
        case .iMessage: "i"
        case .sms: "s"
        case .whatsApp: "W"
        case .mail: "@"
        case .slack: "#"
        case .telegram: "T"
        case .teams: "T"
        case .googleChat: "G"
        case .matrix: "M"
        case .beeper: "B"
        case .signal: "S"
        case .instagram: "I"
        }
    }

    var isMail: Bool { self == .mail }
}

enum ConversationKind: String, Codable, Sendable, Hashable {
    case chat
    case email
}

struct Person: Codable, Sendable, Hashable {
    var name: String
    /// Phone number, address or network handle.
    var handle: String
}

struct Conversation: Identifiable, Codable, Sendable, Hashable {
    var id: String
    var source: Source
    var kind: ConversationKind
    var title: String
    /// The account on the Mac that holds this conversation, for example "Work mail".
    var accountLabel: String
    var participants: [Person]
    var snippet: String
    var lastActivity: Date
    var unreadCount: Int
    var isMuted: Bool
    var isArchived: Bool

    var isGroup: Bool { participants.count > 1 }
    var isUnread: Bool { unreadCount > 0 }
}

enum DeliveryState: String, Codable, Sendable, Hashable {
    /// Queued on the phone, not yet accepted by the Mac.
    case pending
    case sent
    case failed
}

struct Message: Identifiable, Codable, Sendable, Hashable {
    var id: String
    var conversationID: String
    var sender: Person
    var isFromMe: Bool
    var sentAt: Date
    var body: String
    /// Email only.
    var subject: String?
    var to: [String] = []
    var cc: [String] = []
    var delivery: DeliveryState = .sent
    /// Why a send failed, in plain words, shown under it. `nil` for other messages.
    var deliveryNote: String? = nil
}

/// Who wrote a draft. Labels match the Mac (`crates/app/src/drafts_ui.rs`).
enum DraftOrigin: String, Codable, Sendable, Hashable {
    case autoDraft = "auto-draft"
    case claudeCode = "agent-mcp"
    case assistant = "agent"
    case other

    var label: String {
        switch self {
        case .autoDraft: "Auto-draft"
        case .claudeCode: "Claude Code"
        case .assistant: "Assistant"
        case .other: "Draft"
        }
    }
}

/// A reply someone other than the user wrote. Nothing is sent until the user approves it.
struct Draft: Identifiable, Codable, Sendable, Hashable {
    var id: String
    var conversationID: String
    var conversationTitle: String
    var source: Source
    var kind: ConversationKind
    var accountLabel: String
    var origin: DraftOrigin
    var createdAt: Date
    var body: String
    var subject: String?
    var to: [String] = []
    var cc: [String] = []

    /// The person or chat the draft goes to.
    var recipient: String { to.isEmpty ? conversationTitle : to.joined(separator: ", ") }
}

enum ConversationFilter: String, CaseIterable, Codable, Sendable, Hashable, Identifiable {
    /// Everything not archived, newest first.
    case inbox
    /// Not archived, with unread messages.
    case unread
    case archived

    var id: String { rawValue }

    var label: String {
        switch self {
        case .inbox: "Inbox"
        case .unread: "Unread"
        case .archived: "Archived"
        }
    }

    func includes(_ c: Conversation) -> Bool {
        switch self {
        case .inbox: !c.isArchived
        case .unread: !c.isArchived && c.isUnread
        case .archived: c.isArchived
        }
    }
}

/// An opaque position in a list. The service makes it; callers only pass it back.
struct PageCursor: Codable, Sendable, Hashable {
    var token: String
}

struct Page<Item: Sendable>: Sendable {
    var items: [Item]
    /// `nil` when there is nothing more.
    var next: PageCursor?
}

extension Page: Equatable where Item: Equatable {}

struct SearchHit: Identifiable, Sendable, Hashable {
    var conversation: Conversation
    /// The message that matched, or `nil` when the conversation title matched.
    var message: Message?

    var id: String { message.map { "m:\($0.id)" } ?? "c:\(conversation.id)" }
}

/// Things the phone asks the Mac to do. The Mac is the only side that talks to the networks.
enum Command: Sendable, Hashable {
    case send(conversationID: String, body: String, subject: String?)
    /// `editedBody` replaces the draft text before sending.
    case approveDraft(id: String, editedBody: String?)
    case discardDraft(id: String)
    case markRead(conversationID: String)
    case setArchived(conversationID: String, archived: Bool)
    case setMuted(conversationID: String, muted: Bool)
}

enum SyncMode: String, CaseIterable, Codable, Sendable, Hashable, Identifiable {
    case onServer = "on-server"
    case peerToPeer = "peer-to-peer"

    var id: String { rawValue }

    var title: String {
        switch self {
        case .onServer: "On-server sync"
        case .peerToPeer: "Peer-to-peer"
        }
    }

    /// One plain sentence for the chooser.
    var summary: String {
        switch self {
        case .onServer:
            "Your phone and Mac sync through the Birdsong relay, end-to-end encrypted, so it works even when the Mac is asleep for a short time."
        case .peerToPeer:
            "Your phone connects straight to your Mac, at home or over the internet, and no Birdsong server keeps your data."
        }
    }

    var systemImage: String {
        switch self {
        case .onServer: "lock.icloud"
        case .peerToPeer: "point.3.connected.trianglepath.dotted"
        }
    }
}

struct PairedMac: Codable, Sendable, Hashable {
    var id: String
    var name: String
    var pairedAt: Date
}

enum ConnectionState: String, Codable, Sendable, Hashable {
    case notPaired
    case connecting
    case connected
    case offline

    var label: String {
        switch self {
        case .notPaired: "Not paired"
        case .connecting: "Connecting…"
        case .connected: "Connected"
        case .offline: "Offline"
        }
    }
}

struct SyncStatus: Sendable, Hashable {
    var connection: ConnectionState
    var mode: SyncMode?
    var mac: PairedMac?
    var lastSync: Date?
    /// The relay for on-server sync.
    var relayURL: String? = nil
    /// Commands queued on the phone that the Mac has not answered yet.
    var pendingCommands: Int = 0
    /// The last sync problem, in plain words. `nil` after the next success.
    var lastError: String? = nil
    /// Peer-to-peer uses only direct connections: no public relay, no DNS discovery.
    var directOnly: Bool = false

    static let unpaired = SyncStatus(connection: .notPaired, mode: nil, mac: nil, lastSync: nil)
}

/// What changed in the replica. Subscribers apply these to what they show.
enum Change: Sendable, Hashable {
    case conversationUpdated(Conversation)
    case conversationRemoved(id: String)
    case messageAdded(Message)
    case messageUpdated(Message)
    case draftsChanged(count: Int)
    case syncStatus(SyncStatus)
    /// Messages of this conversation changed in a way the app cannot list one by one
    /// (a queued send was delivered or failed). Load its newest messages again.
    case threadChanged(conversationID: String)
    /// Too much changed to list (first sync, a reset). Load everything on screen again.
    case reloadAll
}

enum BirdsongError: Error, Sendable, Equatable, LocalizedError {
    case notPaired
    case invalidPairingCode
    case notFound
    case emptyMessage
    case offline
    case codeExpired
    case unavailable(String)
    case syncFailed(String)

    var errorDescription: String? {
        switch self {
        case .notPaired: "This iPhone is not paired with a Mac."
        case .invalidPairingCode: "This pairing code is not valid. Check the code on your Mac and try again."
        case .notFound: "This item is not on your Mac any more."
        case .emptyMessage: "Type a message first."
        case .offline: "Your Mac cannot be reached. Try again when it is online."
        case .codeExpired: "This code has expired. Show a new code on your Mac and scan it again."
        case let .unavailable(message): message
        case let .syncFailed(message): message
        }
    }
}
