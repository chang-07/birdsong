import Foundation
import Security

/// Thin async wrapper over the Beeper Desktop local REST API
/// (http://localhost:23373). Beeper bridges Discord, Instagram, WhatsApp,
/// Facebook, LinkedIn and more onto one account; this client reads chats and
/// messages and can send, leaving the send *policy* (approval, allowlists) to
/// the connector and UI layers above it.
public struct BeeperClient: Sendable {
    public struct Config: Sendable {
        public var baseURL: URL
        public var token: String
        public init(baseURL: URL = URL(string: "http://localhost:23373")!, token: String) {
            self.baseURL = baseURL
            self.token = token
        }
    }

    let config: Config
    let session: URLSession

    public init(config: Config, session: URLSession = .shared) {
        self.config = config
        self.session = session
    }

    /// Build a client from the token stored in the login keychain under
    /// service `beeper-desktop-api`, account `beeper`.
    public static func fromKeychain() -> BeeperClient? {
        guard let token = Self.keychainToken() else { return nil }
        return BeeperClient(config: .init(token: token))
    }

    public static func saveToken(_ token: String, service: String = "beeper-desktop-api", account: String = "beeper") throws {
        let base: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(base as CFDictionary)
        var add = base
        add[kSecValueData as String] = Data(token.utf8)
        let status = SecItemAdd(add as CFDictionary, nil)
        guard status == errSecSuccess else { throw ConnectorError("could not save the Beeper token (keychain status \(status))") }
    }

    public static func probe(token: String) async throws -> [String] {
        let accounts = try await BeeperClient(config: .init(token: token)).accounts()
        return accounts.compactMap(\.network)
    }

    public static func keychainToken(service: String = "beeper-desktop-api", account: String = "beeper") -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess,
              let data = item as? Data,
              let token = String(data: data, encoding: .utf8), !token.isEmpty
        else { return nil }
        return token
    }

    // MARK: - Requests

    private func request(_ method: String, _ path: String, query: [URLQueryItem] = [], body: Data? = nil) async throws -> Data {
        // `path` already holds the raw room id (e.g. !abc:beeper.com). Do not
        // route it through appendingPathComponent, which percent-encodes the
        // ':' and makes Beeper 404. Build the string directly; attach query via
        // URLComponents so only the query is encoded.
        var urlString = config.baseURL.absoluteString + path
        if !query.isEmpty {
            var qc = URLComponents()
            qc.queryItems = query
            urlString += "?" + (qc.percentEncodedQuery ?? "")
        }
        guard let url = URL(string: urlString) else { throw ConnectorError("bad URL: \(urlString)") }
        var req = URLRequest(url: url)
        req.httpMethod = method
        req.setValue("Bearer \(config.token)", forHTTPHeaderField: "Authorization")
        if let body {
            req.httpBody = body
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, resp) = try await session.data(for: req)
        guard let http = resp as? HTTPURLResponse else { throw ConnectorError("no HTTP response") }
        guard (200..<300).contains(http.statusCode) else {
            let detail = String(data: data, encoding: .utf8) ?? ""
            throw ConnectorError("Beeper API \(http.statusCode): \(detail.prefix(200))")
        }
        return data
    }

    private static let decoder = JSONDecoder()

    // MARK: - Reads

    public func accounts() async throws -> [BeeperAccount] {
        try Self.decoder.decode([BeeperAccount].self, from: try await request("GET", "/v1/accounts"))
    }

    public func chats(limit: Int = 50, accountIDs: [String] = [], cursor: String? = nil) async throws -> BeeperList<BeeperChat> {
        var q = [URLQueryItem(name: "limit", value: String(limit))]
        if !accountIDs.isEmpty { q.append(URLQueryItem(name: "accountIDs", value: accountIDs.joined(separator: ","))) }
        if let cursor { q.append(URLQueryItem(name: "cursor", value: cursor)) }
        return try Self.decoder.decode(BeeperList<BeeperChat>.self, from: try await request("GET", "/v1/chats", query: q))
    }

    public func chat(id: String) async throws -> BeeperChat {
        try Self.decoder.decode(BeeperChat.self, from: try await request("GET", "/v1/chats/\(id)"))
    }

    public func messages(chatID: String, cursor: String? = nil, direction: String? = nil) async throws -> BeeperList<BeeperMessage> {
        var q: [URLQueryItem] = []
        if let cursor { q.append(URLQueryItem(name: "cursor", value: cursor)) }
        if let direction { q.append(URLQueryItem(name: "direction", value: direction)) }
        let path = "/v1/chats/\(chatID)/messages"
        return try Self.decoder.decode(BeeperList<BeeperMessage>.self, from: try await request("GET", path, query: q))
    }

    // MARK: - Send (policy lives above this call)

    @discardableResult
    public func send(chatID: String, text: String, replyToMessageID: String? = nil) async throws -> BeeperSendResult {
        var body: [String: Any] = ["text": text]
        if let replyToMessageID { body["replyToMessageID"] = replyToMessageID }
        let data = try JSONSerialization.data(withJSONObject: body)
        let path = "/v1/chats/\(chatID)/messages"
        return try Self.decoder.decode(BeeperSendResult.self, from: try await request("POST", path, body: data))
    }

    public func markRead(chatID: String) async throws {
        let path = "/v1/chats/\(chatID)/read"
        _ = try await request("POST", path)
    }
}

// MARK: - Wire models (subsets of the Beeper API schema)

public struct BeeperList<T: Decodable & Sendable>: Decodable, Sendable {
    public let items: [T]
    public let hasMore: Bool?
    public let oldestCursor: String?
    public let newestCursor: String?
}

public struct BeeperUser: Decodable, Sendable {
    public let id: String?
    public let username: String?
    public let fullName: String?
    public let isSelf: Bool?
    public let imgURL: String?
}

public struct BeeperAccount: Decodable, Sendable {
    public let accountID: String
    public let network: String?
    public let user: BeeperUser?
    public let status: String?
}

public struct BeeperChat: Decodable, Sendable {
    public let id: String
    public let accountID: String?
    public let network: String?
    public let title: String?
    public let type: String?
    public let isReadOnly: Bool?
    public let lastActivity: String?
    public let unreadCount: Int?
    public let isArchived: Bool?
    public let isMuted: Bool?
    public let imgURL: String?
    public let participants: BeeperList<BeeperUser>?
}

public struct BeeperAttachment: Decodable, Sendable {
    public let id: String?
    public let type: String?
    public let srcURL: String?
    public let mimeType: String?
    public let fileName: String?
    public let fileSize: Double?
}

public struct BeeperMessage: Decodable, Sendable {
    public let id: String
    public let chatID: String?
    public let senderID: String?
    public let senderName: String?
    public let timestamp: String?
    public let text: String?
    public let isSender: Bool?
    public let isUnread: Bool?
    public let attachments: [BeeperAttachment]?
    public let linkedMessageID: String?
    public let reactions: [BeeperReaction]?
}

public struct BeeperReaction: Decodable, Sendable {
    public let participantID: String?
    public let reactionKey: String?
    public let emoji: Bool?
}

public struct BeeperSendResult: Decodable, Sendable {
    public let chatID: String?
    public let pendingMessageID: String?
}
