import Foundation

/// One logical IMAP response line: the text with literals lifted out, plus the
/// literal payloads in the order they appeared.
public struct IMAPLine: Sendable {
    public var text: String
    public var literals: [Data]
}

public struct IMAPResponse: Sendable {
    public var untagged: [IMAPLine]
    public var status: String   // OK / NO / BAD
    public var text: String

    public var isOK: Bool { status == "OK" }
}

public struct IMAPError: LocalizedError {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}

/// A deliberately small IMAP4rev1 client: enough to log in, select a mailbox,
/// fetch messages, flag them, and hold an IDLE connection open.
public actor IMAPClient {
    private let connection: LineConnection
    private var tagCounter = 0
    private var idleTag: String?

    public private(set) var exists = 0
    public private(set) var uidValidity: String = ""

    public init(host: String, port: UInt16, useTLS: Bool = true) {
        connection = LineConnection(host: host, port: port, useTLS: useTLS)
    }

    public func connect() async throws {
        try await connection.connect()
        let greeting = try await connection.readLine()
        guard greeting.hasPrefix("* OK") || greeting.hasPrefix("* PREAUTH") else {
            throw IMAPError("unexpected greeting: \(greeting)")
        }
    }

    public func login(user: String, password: String) async throws {
        let response = try await execute("LOGIN \(Self.quote(user)) \(Self.quote(password))")
        guard response.isOK else {
            throw IMAPError("login failed: \(response.text)")
        }
    }

    /// SASL XOAUTH2. On failure the server sends a base64 error payload and
    /// waits for an empty continuation line before it will report the tag.
    public func authenticateOAuth(user: String, accessToken: String) async throws {
        let tag = nextTag()
        let credential = XOAuth2.initialResponse(user: user, accessToken: accessToken)
        try await connection.write("\(tag) AUTHENTICATE XOAUTH2 \(credential)\r\n")

        while true {
            let line = try await connection.readLine()
            if line.hasPrefix("+") {
                // Acknowledge the challenge so the server produces its verdict.
                try await connection.write("\r\n")
                continue
            }
            if line.hasPrefix("\(tag) ") {
                let remainder = line.dropFirst(tag.count + 1)
                guard remainder.hasPrefix("OK") else {
                    throw IMAPError("OAuth sign-in was rejected: \(remainder)")
                }
                return
            }
        }
    }

    @discardableResult
    public func select(mailbox: String) async throws -> IMAPResponse {
        let response = try await execute("SELECT \(Self.quote(mailbox))")
        guard response.isOK else { throw IMAPError("could not open \(mailbox): \(response.text)") }

        for line in response.untagged {
            if let count = Self.match(#"^\* (\d+) EXISTS"#, in: line.text, group: 1) {
                exists = Int(count) ?? 0
            }
            if let validity = Self.match(#"UIDVALIDITY (\d+)"#, in: line.text, group: 1) {
                uidValidity = validity
            }
        }
        return response
    }

    public struct FetchedMessage: Sendable {
        public let uid: Int
        public let flags: [String]
        public let source: Data
    }

    /// Fetch a range of messages with their flags and full source.
    /// `byUID` selects `UID FETCH` (stable ids) over sequence numbers.
    public func fetch(range: String, byUID: Bool) async throws -> [FetchedMessage] {
        let command = "\(byUID ? "UID " : "")FETCH \(range) (UID FLAGS BODY.PEEK[])"
        let response = try await execute(command)
        guard response.isOK else { throw IMAPError("fetch failed: \(response.text)") }

        var results: [FetchedMessage] = []
        for line in response.untagged where line.text.contains("FETCH") {
            guard let uidText = Self.match(#"UID (\d+)"#, in: line.text, group: 1),
                  let uid = Int(uidText), let source = line.literals.last else { continue }
            let flagList = Self.match(#"FLAGS \(([^)]*)\)"#, in: line.text, group: 1) ?? ""
            let flags = flagList.split(separator: " ").map(String.init)
            results.append(FetchedMessage(uid: uid, flags: flags, source: source))
        }
        return results
    }

    public func addSeenFlag(uid: Int) async throws {
        _ = try await execute("UID STORE \(uid) +FLAGS (\\Seen)")
    }

    /// Search for a message by its Message-ID header. Used to flag a message
    /// whose UID we did not keep.
    public func searchMessageID(_ messageID: String) async throws -> [Int] {
        let response = try await execute("UID SEARCH HEADER MESSAGE-ID \(Self.quote(messageID))")
        guard response.isOK else { return [] }
        for line in response.untagged where line.text.hasPrefix("* SEARCH") {
            return line.text.dropFirst("* SEARCH".count)
                .split(separator: " ")
                .compactMap { Int($0) }
        }
        return []
    }

    /// Enter IDLE and return when the server reports activity, the refresh
    /// deadline passes, or `stopIdling()` is called. Returns the untagged
    /// lines the server sent, so the caller can tell "new mail" from noise.
    public func idle(refreshAfter seconds: TimeInterval = 24 * 60) async throws -> [IMAPLine] {
        let tag = nextTag()
        idleTag = tag
        try await connection.write("\(tag) IDLE\r\n")

        // The server answers "+ idling" before anything else.
        let confirmation = try await connection.readLine()
        guard confirmation.hasPrefix("+") else {
            idleTag = nil
            throw IMAPError("server refused IDLE: \(confirmation)")
        }

        // Ending IDLE by writing DONE lets the pending read drain normally, so
        // no server notification is ever dropped on the floor.
        let refresh = Task { [weak self] in
            try? await Task.sleep(for: .seconds(seconds))
            guard !Task.isCancelled else { return }
            await self?.stopIdling()
        }
        defer { refresh.cancel() }

        var lines: [IMAPLine] = []
        while true {
            let line = try await readLogicalLine()
            if line.text.hasPrefix("\(tag) ") {
                idleTag = nil
                return lines
            }
            lines.append(line)
        }
    }

    /// Ask the server to end IDLE. Safe to call when not idling.
    public func stopIdling() async {
        guard idleTag != nil else { return }
        try? await connection.write("DONE\r\n")
    }

    public func logout() async {
        _ = try? await execute("LOGOUT")
        await connection.close()
    }

    public func close() async {
        await connection.close()
    }

    // MARK: - Protocol plumbing

    private func nextTag() -> String {
        tagCounter += 1
        return String(format: "A%04d", tagCounter)
    }

    @discardableResult
    public func execute(_ command: String) async throws -> IMAPResponse {
        let tag = nextTag()
        try await connection.write("\(tag) \(command)\r\n")

        var untagged: [IMAPLine] = []
        while true {
            let line = try await readLogicalLine()
            if line.text.hasPrefix("\(tag) ") {
                let remainder = line.text.dropFirst(tag.count + 1)
                let parts = remainder.split(separator: " ", maxSplits: 1)
                let status = parts.first.map(String.init) ?? "BAD"
                let text = parts.count > 1 ? String(parts[1]) : ""
                return IMAPResponse(untagged: untagged, status: status, text: text)
            }
            untagged.append(line)
        }
    }

    /// Read one response line, transparently consuming any `{n}` literals and
    /// the continuation text that follows them.
    private func readLogicalLine() async throws -> IMAPLine {
        var text = try await connection.readLine()
        var literals: [Data] = []

        while let size = Self.trailingLiteralSize(text) {
            let payload = try await connection.read(count: size)
            literals.append(payload)
            // Drop the "{n}" marker; the rest of the line follows the literal.
            if let brace = text.lastIndex(of: "{") {
                text = String(text[..<brace])
            }
            text += try await connection.readLine()
        }
        return IMAPLine(text: text, literals: literals)
    }

    static func trailingLiteralSize(_ line: String) -> Int? {
        guard line.hasSuffix("}"), let brace = line.lastIndex(of: "{") else { return nil }
        var digits = String(line[line.index(after: brace)..<line.index(before: line.endIndex)])
        // "{123+}" is the non-synchronising literal form.
        if digits.hasSuffix("+") { digits.removeLast() }
        guard let size = Int(digits), size >= 0 else { return nil }
        return size
    }

    static func quote(_ value: String) -> String {
        let escaped = value
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
        return "\"\(escaped)\""
    }

    static func match(_ pattern: String, in text: String, group: Int) -> String? {
        guard let regex = try? NSRegularExpression(pattern: pattern),
              let result = regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
              let range = Range(result.range(at: group), in: text) else { return nil }
        return String(text[range])
    }
}
