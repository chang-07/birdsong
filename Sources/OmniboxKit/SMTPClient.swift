import Foundation

public struct SMTPError: LocalizedError {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}

/// SMTP over implicit TLS (465), or STARTTLS on 587 for providers such as
/// Microsoft 365 that offer nothing else.
public actor SMTPClient {
    private let connection: any SMTPTransport
    private let host: String
    private let startTLS: Bool

    public init(host: String, port: UInt16 = 465) {
        self.host = host
        startTLS = port == 587
        connection = startTLS
            ? StartTLSConnection(host: host, port: port)
            : LineConnection(host: host, port: port, useTLS: true)
    }

    private func greet() async throws {
        try await connection.connect()
        _ = try await expect(code: 220)
        try await command("EHLO omnibox.local", expecting: 250)
        if startTLS, let tls = connection as? StartTLSConnection {
            try await command("STARTTLS", expecting: 220)
            await tls.startTLS()
            try await command("EHLO omnibox.local", expecting: 250)
        }
    }

    private func authenticate(user: String, password: String) async throws {
        // AUTH PLAIN carries \0user\0password base64-encoded in one round trip.
        var payload = Data()
        payload.append(0)
        payload.append(contentsOf: Array(user.utf8))
        payload.append(0)
        payload.append(contentsOf: Array(password.utf8))
        try await command("AUTH PLAIN \(payload.base64EncodedString())", expecting: 235)
    }

    /// Connect, greet, and authenticate with a password.
    public func open(user: String, password: String) async throws {
        try await greet()
        try await authenticate(user: user, password: password)
    }

    /// Connect, greet, and authenticate with an OAuth access token.
    public func open(user: String, accessToken: String) async throws {
        try await greet()

        let credential = XOAuth2.initialResponse(user: user, accessToken: accessToken)
        try await connection.write("AUTH XOAUTH2 \(credential)\r\n")
        let reply = try await connection.readLine()

        if reply.hasPrefix("334") {
            // A challenge here means refusal; an empty line draws out the error.
            try await connection.write("\r\n")
            let detail = try await connection.readLine()
            throw SMTPError("OAuth sign-in was rejected: \(detail)")
        }
        guard reply.hasPrefix("235") else {
            throw SMTPError("OAuth sign-in was rejected: \(reply)")
        }
    }

    public func deliver(envelopeFrom: String, recipients: [String], message: Data) async throws {
        guard !recipients.isEmpty else { throw SMTPError("no recipients") }
        try await command("MAIL FROM:<\(envelopeFrom)>", expecting: 250)
        for recipient in recipients {
            try await command("RCPT TO:<\(recipient)>", expecting: 250)
        }
        try await command("DATA", expecting: 354)
        try await connection.write(Self.dotStuff(message))
        try await connection.write("\r\n.\r\n")
        _ = try await expect(code: 250)
        try? await command("QUIT", expecting: 221)
        await connection.close()
    }

    public func quit() async {
        try? await command("QUIT", expecting: 221)
        await connection.close()
    }

    private func command(_ text: String, expecting code: Int) async throws {
        try await connection.write(text + "\r\n")
        _ = try await expect(code: code)
    }

    /// Read a (possibly multi-line) reply and check its status code.
    @discardableResult
    private func expect(code: Int) async throws -> String {
        var lines: [String] = []
        while true {
            let line = try await connection.readLine()
            lines.append(line)
            // "250-extension" continues; "250 done" ends the reply.
            let isFinal = line.count < 4 || line[line.index(line.startIndex, offsetBy: 3)] != "-"
            if isFinal {
                let status = Int(line.prefix(3)) ?? 0
                guard status == code else {
                    throw SMTPError("server said: \(lines.joined(separator: " "))")
                }
                return lines.joined(separator: "\n")
            }
        }
    }

    /// A line consisting of a single "." would end DATA early, so it is escaped.
    static func dotStuff(_ data: Data) -> Data {
        var output = Data()
        var lineStart = true
        for byte in data {
            if lineStart && byte == 0x2E { output.append(0x2E) }
            output.append(byte)
            lineStart = (byte == 0x0A)
        }
        return output
    }
}

/// Builds the RFC 5322 message Omnibox sends when replying.
public enum MessageBuilder {
    public static func reply(
        fromName: String,
        fromAddress: String,
        to recipients: [String],
        cc: [String] = [],
        subject: String,
        body: String,
        inReplyTo: String?,
        references: [String],
        date: Date = Date(),
        messageID: String = "<\(UUID().uuidString)@omnibox.local>"
    ) -> Data {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.dateFormat = "EEE, d MMM yyyy HH:mm:ss Z"

        var headers = [
            "From: \(encodeHeaderIfNeeded(fromName)) <\(fromAddress)>",
            "To: \(recipients.joined(separator: ", "))",
            "Subject: \(encodeHeaderIfNeeded(subject))",
            "Date: \(formatter.string(from: date))",
            "Message-ID: \(messageID)",
            "MIME-Version: 1.0",
            "Content-Type: text/plain; charset=utf-8",
            "Content-Transfer-Encoding: 8bit",
        ]
        if !cc.isEmpty {
            headers.insert("Cc: \(cc.joined(separator: ", "))", at: 2)
        }
        if let inReplyTo {
            headers.append("In-Reply-To: \(inReplyTo)")
        }
        if !references.isEmpty {
            headers.append("References: \(references.joined(separator: " "))")
        }

        let normalizedBody = body
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\n", with: "\r\n")
        return Data((headers.joined(separator: "\r\n") + "\r\n\r\n" + normalizedBody).utf8)
    }

    /// Non-ASCII header text has to travel as an RFC 2047 encoded-word.
    static func encodeHeaderIfNeeded(_ text: String) -> String {
        guard text.contains(where: { !$0.isASCII }) else { return text }
        let encoded = Data(text.utf8).base64EncodedString()
        return "=?utf-8?B?\(encoded)?="
    }
}
