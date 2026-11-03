import Foundation

public enum AuthMethod: String, Codable, Sendable {
    case password
    case oauth
}

/// On-disk account configuration. One flat shape with a `kind` discriminator,
/// so the file stays readable and hand-editable.
///
/// Secrets are **not** stored here. Passwords, OAuth refresh tokens, and Matrix
/// access tokens live in the login keychain, keyed by account id; this file
/// holds only hostnames, ports, and usernames.
public struct AccountConfig: Codable, Sendable, Identifiable {
    public enum Kind: String, Codable, Sendable {
        case imap
        case matrix
        case demo
        /// Beeper Desktop local API: one account that fans out to every
        /// network Beeper bridges (Discord, Instagram, WhatsApp, ...).
        case beeper
        case imessage
    }

    public var id: String
    public var kind: Kind
    public var label: String
    public var color: String? = nil

    // Shared
    /// Email address, or Matrix user id — whichever identifies "me".
    public var address: String
    public var displayName: String? = nil
    public var auth: AuthMethod? = nil

    // IMAP / SMTP
    public var imap: ServerConfig? = nil
    public var smtp: ServerConfig? = nil
    public var mailbox: String? = nil
    public var backfill: Int? = nil
    /// Only the client id; the matching secret lives in the keychain.
    public var oauthClientID: String? = nil
    public var oauthProvider: String? = nil

    // Matrix
    public var homeserver: String? = nil

    // Demo
    public var presentsAs: AccountKind? = nil
    public var liveInterval: Double? = nil

    public struct ServerConfig: Codable, Sendable {
        public var host: String
        public var port: Int?
        public var user: String
        /// Legacy inline password. Newly added accounts leave this nil and use
        /// the keychain; it is still read so older config files keep working.
        public var password: String?

        public init(host: String, port: Int? = nil, user: String, password: String? = nil) {
            self.host = host
            self.port = port
            self.user = user
            self.password = password
        }
    }

    /// Declared explicitly because the synthesized memberwise initialiser is
    /// internal, and the app module needs to build these.
    public init(
        id: String, kind: Kind, label: String, color: String? = nil, address: String,
        displayName: String? = nil, auth: AuthMethod? = nil,
        imap: ServerConfig? = nil, smtp: ServerConfig? = nil, mailbox: String? = nil,
        backfill: Int? = nil, oauthClientID: String? = nil, homeserver: String? = nil,
        presentsAs: AccountKind? = nil, liveInterval: Double? = nil
    ) {
        self.id = id
        self.kind = kind
        self.label = label
        self.color = color
        self.address = address
        self.displayName = displayName
        self.auth = auth
        self.imap = imap
        self.smtp = smtp
        self.mailbox = mailbox
        self.backfill = backfill
        self.oauthClientID = oauthClientID
        self.homeserver = homeserver
        self.presentsAs = presentsAs
        self.liveInterval = liveInterval
    }

    public var authMethod: AuthMethod { auth ?? .password }

    public var accountKind: AccountKind {
        switch kind {
        case .imap: return .email
        case .matrix, .beeper, .imessage: return .matrix
        case .demo: return presentsAs ?? .email
        }
    }

    public var defaultColor: String {
        color ?? (accountKind == .matrix ? "#4DAB6D" : "#2383E2")
    }

    /// True when this account can send, rather than only read.
    public var canSend: Bool {
        kind != .imap || smtp != nil
    }
}

public struct Configuration: Codable, Sendable {
    public var accounts: [AccountConfig]

    /// Shipped default: two credential-free demo accounts, one presenting as
    /// email and one as Matrix, so a fresh install shows a real unified inbox
    /// before the user has typed anything.
    public static let demo = Configuration(accounts: [
        AccountConfig(
            id: "demo-mail", kind: .demo, label: "Demo Mail", color: "#2383E2",
            address: "you@demo.example", presentsAs: .email, liveInterval: 45
        ),
        AccountConfig(
            id: "demo-matrix", kind: .demo, label: "Demo Matrix", color: "#4DAB6D",
            address: "@you:demo.omnibox", presentsAs: .matrix, liveInterval: 70
        ),
    ])

    public init(accounts: [AccountConfig]) {
        self.accounts = accounts
    }

    /// An empty configuration — the default for a fresh install, which then
    /// shows the "add an account" empty state.
    public static let empty = Configuration(accounts: [])

    public static func load(from url: URL) throws -> Configuration {
        guard FileManager.default.fileExists(atPath: url.path) else {
            try Configuration.empty.write(to: url)
            return .empty
        }
        return try JSONDecoder().decode(Configuration.self, from: Data(contentsOf: url))
    }

    public func write(to url: URL) throws {
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true
        )
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try encoder.encode(self).write(to: url, options: .atomic)
        // Belt and braces: no secrets should be in here, but keep it private.
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
    }

    /// Migrate any inline passwords into the keychain and strip them from the
    /// file, so an upgrade does not leave credentials sitting on disk.
    public mutating func migrateSecretsToKeychain() -> Bool {
        var changed = false
        for index in accounts.indices {
            if let password = accounts[index].imap?.password, !password.isEmpty {
                try? Keychain.set(password, for: Keychain.key(accountID: accounts[index].id, purpose: .imap))
                accounts[index].imap?.password = nil
                changed = true
            }
            if let password = accounts[index].smtp?.password, !password.isEmpty {
                try? Keychain.set(password, for: Keychain.key(accountID: accounts[index].id, purpose: .smtp))
                accounts[index].smtp?.password = nil
                changed = true
            }
        }
        return changed
    }
}

public extension AccountConfig {
    var account: Account {
        Account(id: id, kind: accountKind, label: label, selfHandle: address, colorHex: defaultColor)
    }

    /// A stable, filesystem-safe id derived from the address.
    static func makeID(label: String, address: String) -> String {
        let base = "\(label)-\(address)".lowercased()
        let allowed = base.map { $0.isLetter || $0.isNumber ? $0 : "-" }
        return String(allowed).replacingOccurrences(of: "--", with: "-")
    }
}
