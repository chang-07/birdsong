import Foundation

/// Verifies an account actually works before it is saved, so a typo surfaces
/// in the setup sheet rather than as a red dot in the sidebar later.
public enum AccountSetup {

    public struct TestResult: Sendable {
        public var canReceive: Bool
        public var canSend: Bool
        public var receiveError: String?
        public var sendError: String?
        /// Mailbox size, when the login succeeded — useful reassurance.
        public var messageCount: Int?

        public var succeeded: Bool { canReceive }
    }

    /// Attempts a real IMAP login (and an SMTP handshake when configured).
    public static func testMail(
        imap: AccountConfig.ServerConfig,
        smtp: AccountConfig.ServerConfig?,
        mailbox: String,
        secret: ResolvedSecret
    ) async -> TestResult {
        var result = TestResult(canReceive: false, canSend: false)

        let client = IMAPClient(host: imap.host, port: UInt16(exactly: imap.port ?? 993) ?? 993, useTLS: true)
        do {
            try await client.connect()
            switch secret {
            case .password(let password):
                try await client.login(user: imap.user, password: password)
            case .accessToken(let token):
                try await client.authenticateOAuth(user: imap.user, accessToken: token)
            }
            try await client.select(mailbox: mailbox)
            result.canReceive = true
            result.messageCount = await client.exists
            await client.logout()
        } catch {
            result.receiveError = describe(error)
            await client.close()
            return result
        }

        guard let smtp else { return result }

        let sender = SMTPClient(host: smtp.host, port: UInt16(exactly: smtp.port ?? 465) ?? 465)
        do {
            switch secret {
            case .password(let password):
                try await sender.open(user: smtp.user, password: password)
            case .accessToken(let token):
                try await sender.open(user: smtp.user, accessToken: token)
            }
            result.canSend = true
        } catch {
            result.sendError = describe(error)
        }
        return result
    }

    /// Logs into a homeserver and returns the access token to store.
    public static func testMatrix(
        homeserver: URL, userID: String, password: String
    ) async -> (token: String?, error: String?) {
        var request = URLRequest(url: homeserver.appendingPathComponent("_matrix/client/v3/login"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.timeoutInterval = 20
        request.httpBody = try? JSONSerialization.data(withJSONObject: [
            "type": "m.login.password",
            "identifier": ["type": "m.id.user", "user": userID],
            "password": password,
            "initial_device_display_name": "Omnibox",
        ])

        do {
            let (data, response) = try await URLSession.shared.data(for: request)
            let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
            let status = (response as? HTTPURLResponse)?.statusCode ?? 0

            guard (200..<300).contains(status) else {
                return (nil, (json["error"] as? String) ?? "sign-in failed (HTTP \(status))")
            }
            guard let token = json["access_token"] as? String else {
                return (nil, "the homeserver returned no access token")
            }
            return (token, nil)
        } catch {
            return (nil, error.localizedDescription)
        }
    }

    /// Finds the homeserver for a user id via `.well-known` discovery.
    ///
    /// The domain in `@user:example.com` names the *identity*, not necessarily
    /// the server: Beeper users are `@x:beeper.com` but their homeserver is
    /// matrix.beeper.com. The spec's discovery step is what resolves that, and
    /// without it every such account fails to sign in for no visible reason.
    public static func discoverHomeserver(forUserID userID: String) async -> URL? {
        let domain = userID.split(separator: ":").dropFirst().joined(separator: ":")
        guard !domain.isEmpty else { return nil }

        if let wellKnown = URL(string: "https://\(domain)/.well-known/matrix/client") {
            var request = URLRequest(url: wellKnown)
            request.timeoutInterval = 8
            if let (data, response) = try? await URLSession.shared.data(for: request),
               let status = (response as? HTTPURLResponse)?.statusCode,
               (200..<300).contains(status),
               let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
               let homeserver = json["m.homeserver"] as? [String: Any],
               let base = homeserver["base_url"] as? String,
               let url = URL(string: base.hasSuffix("/") ? String(base.dropLast()) : base) {
                return url
            }
        }

        // No discovery document: the domain itself is the conventional guess.
        return URL(string: "https://\(domain)")
    }

    /// Confirms a homeserver is reachable and speaks the client-server API.
    public static func probeHomeserver(_ url: URL) async -> Bool {
        var request = URLRequest(url: url.appendingPathComponent("_matrix/client/versions"))
        request.timeoutInterval = 10
        guard let (_, response) = try? await URLSession.shared.data(for: request) else { return false }
        return (200..<300).contains((response as? HTTPURLResponse)?.statusCode ?? 0)
    }

    static func describe(_ error: Error) -> String {
        if let imap = error as? IMAPError { return imap.message }
        if let smtp = error as? SMTPError { return smtp.message }
        if let network = error as? NetworkError { return network.message }
        if let connector = error as? ConnectorError { return connector.message }
        return error.localizedDescription
    }
}
