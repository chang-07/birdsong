import Foundation
import Network
import CryptoKit
import AppKit

/// OAuth 2.0 for mail, using the installed-app flow: PKCE plus a loopback
/// redirect on an ephemeral port. Google requires this shape for desktop
/// clients — there is no way to use OAuth with a client you do not own, which
/// is why the client id is configuration rather than something baked in.
public struct OAuthProvider: Sendable {
    public let authorizationEndpoint: URL
    public let tokenEndpoint: URL
    public let scope: String
    public var sendsScopeOnRefresh = false

    public static func named(_ name: String?) -> OAuthProvider {
        switch name?.lowercased() {
        case "microsoft", "outlook", "office365": return .microsoft
        case "fastmail": return .fastmail
        default: return .google
        }
    }

    public static let microsoft = OAuthProvider(
        authorizationEndpoint: URL(string: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize")!,
        tokenEndpoint: URL(string: "https://login.microsoftonline.com/common/oauth2/v2.0/token")!,
        scope: "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access",
        sendsScopeOnRefresh: true
    )

    public static let fastmail = OAuthProvider(
        authorizationEndpoint: URL(string: "https://api.fastmail.com/oauth/authorize")!,
        tokenEndpoint: URL(string: "https://api.fastmail.com/oauth/refresh")!,
        scope: "https://www.fastmail.com/dev/protocol-imap https://www.fastmail.com/dev/protocol-smtp"
    )

    public static let google = OAuthProvider(
        authorizationEndpoint: URL(string: "https://accounts.google.com/o/oauth2/v2/auth")!,
        tokenEndpoint: URL(string: "https://oauth2.googleapis.com/token")!,
        // mail.google.com covers IMAP and SMTP; openid/email make the sign-in
        // return which address was chosen, so the user never types it.
        scope: "https://mail.google.com/ openid email"
    )
}

public struct OAuthTokens: Sendable {
    public var accessToken: String
    public var refreshToken: String?
    public var expiresAt: Date
    /// The signed-in address, lifted from the id_token when one was issued.
    public var email: String?

    public var isExpired: Bool {
        // Refresh a little early so a token cannot die mid-connection.
        Date().addingTimeInterval(60) >= expiresAt
    }
}

/// The OAuth client this installation uses.
///
/// Google only issues tokens to a registered client, and there is nothing
/// sensible to ship: an embedded secret in an open source app is not a secret,
/// and borrowing another client's id would be using someone else's identity.
/// So it is configured once, here, and every account added afterwards reuses it.
public enum MicrosoftAppCredentials {
    private static let clientIDDefault = "com.omnibox.microsoft-client-id"

    public static var clientID: String? {
        get {
            let v = UserDefaults.standard.string(forKey: clientIDDefault)?.trimmingCharacters(in: .whitespacesAndNewlines)
            return (v?.isEmpty ?? true) ? nil : v
        }
        set { UserDefaults.standard.set(newValue, forKey: clientIDDefault) }
    }
}

public enum GoogleAppCredentials {
    private static let clientIDDefault = "com.omnibox.google-client-id"
    private static let clientSecretDefault = "com.omnibox.google-client-secret"

    public static var clientID: String? {
        get { nonEmpty(UserDefaults.standard.string(forKey: clientIDDefault)) }
        set { UserDefaults.standard.set(newValue, forKey: clientIDDefault) }
    }

    /// Deliberately in preferences rather than the keychain.
    ///
    /// Google states that the client secret for an installed application "is
    /// not treated as a secret" — the loopback flow relies on PKCE, not on it
    /// staying hidden. Keeping it here also keeps the one-time setup off the
    /// keychain, whose ACLs are invalidated by every rebuild of an ad-hoc
    /// signed bundle. Real account passwords still go to the keychain.
    public static var clientSecret: String? {
        get { nonEmpty(UserDefaults.standard.string(forKey: clientSecretDefault)) }
        set { UserDefaults.standard.set(newValue, forKey: clientSecretDefault) }
    }

    /// Stores the pair and confirms both read back.
    public static func store(clientID id: String, clientSecret secret: String) throws {
        self.clientID = id
        self.clientSecret = secret
        UserDefaults.standard.synchronize()

        guard self.clientID == id, self.clientSecret == secret else {
            throw OAuthError("The client credentials did not save.")
        }
    }

    private static func nonEmpty(_ value: String?) -> String? {
        (value?.isEmpty ?? true) ? nil : value
    }

    /// Google's desktop flow sends both halves at the token exchange, so a
    /// client id on its own is not enough to sign in with.
    public static var isConfigured: Bool { clientID != nil && clientSecret != nil }

    public static func forget() {
        UserDefaults.standard.removeObject(forKey: clientIDDefault)
        UserDefaults.standard.removeObject(forKey: clientSecretDefault)
    }
}

public struct OAuthError: LocalizedError {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}

public actor OAuthClient {
    private let provider: OAuthProvider
    private let clientID: String
    private let clientSecret: String?

    public init(provider: OAuthProvider = .google, clientID: String, clientSecret: String?) {
        self.provider = provider
        self.clientID = clientID
        self.clientSecret = clientSecret
    }

    /// Opens the system browser, waits for the redirect, and exchanges the
    /// resulting code for tokens.
    public func authorize(loginHint: String?) async throws -> OAuthTokens {
        let verifier = Self.randomURLSafeString(64)
        let challenge = Self.codeChallenge(for: verifier)

        let listener = try LoopbackListener()
        let port = try await listener.start()
        let redirectURI = "http://127.0.0.1:\(port)"

        var components = URLComponents(url: provider.authorizationEndpoint, resolvingAgainstBaseURL: false)!
        var items = [
            URLQueryItem(name: "client_id", value: clientID),
            URLQueryItem(name: "redirect_uri", value: redirectURI),
            URLQueryItem(name: "response_type", value: "code"),
            URLQueryItem(name: "scope", value: provider.scope),
            URLQueryItem(name: "code_challenge", value: challenge),
            URLQueryItem(name: "code_challenge_method", value: "S256"),
            // Without these Google returns no refresh token on repeat consents.
            URLQueryItem(name: "access_type", value: "offline"),
            URLQueryItem(name: "prompt", value: "consent"),
        ]
        if let loginHint {
            items.append(URLQueryItem(name: "login_hint", value: loginHint))
        }
        components.queryItems = items

        guard let authorizationURL = components.url else {
            await listener.stop()
            throw OAuthError("could not build the authorization URL")
        }

        // The browser is the only place the user should ever type a password.
        await MainActor.run { NSWorkspace.shared.open(authorizationURL) }

        let code: String
        do {
            code = try await listener.awaitCode()
        } catch {
            await listener.stop()
            throw error
        }
        await listener.stop()

        return try await exchange(code: code, verifier: verifier, redirectURI: redirectURI)
    }

    private func exchange(code: String, verifier: String, redirectURI: String) async throws -> OAuthTokens {
        var fields = [
            "client_id": clientID,
            "code": code,
            "code_verifier": verifier,
            "grant_type": "authorization_code",
            "redirect_uri": redirectURI,
        ]
        if let clientSecret { fields["client_secret"] = clientSecret }
        return try await post(fields)
    }

    public func refresh(refreshToken: String) async throws -> OAuthTokens {
        var fields = [
            "client_id": clientID,
            "refresh_token": refreshToken,
            "grant_type": "refresh_token",
        ]
        if let clientSecret { fields["client_secret"] = clientSecret }
        if provider.sendsScopeOnRefresh { fields["scope"] = provider.scope }

        var tokens = try await post(fields)
        // A refresh response usually omits the refresh token; keep the old one.
        if tokens.refreshToken == nil { tokens.refreshToken = refreshToken }
        return tokens
    }

    private func post(_ fields: [String: String]) async throws -> OAuthTokens {
        var request = URLRequest(url: provider.tokenEndpoint)
        request.httpMethod = "POST"
        request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        request.httpBody = Data(
            fields.map { "\($0.key)=\(Self.formEncode($0.value))" }.joined(separator: "&").utf8
        )

        let (data, response) = try await URLSession.shared.data(for: request)
        let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]

        guard let status = (response as? HTTPURLResponse)?.statusCode, (200..<300).contains(status) else {
            let detail = (json["error_description"] as? String)
                ?? (json["error"] as? String)
                ?? "token request failed"
            throw OAuthError(detail)
        }
        guard let accessToken = json["access_token"] as? String else {
            throw OAuthError("token response contained no access token")
        }
        let lifetime = (json["expires_in"] as? Double) ?? 3600
        return OAuthTokens(
            accessToken: accessToken,
            refreshToken: json["refresh_token"] as? String,
            expiresAt: Date().addingTimeInterval(lifetime),
            email: (json["id_token"] as? String).flatMap(Self.email(fromIDToken:))
        )
    }

    /// Pulls the `email` claim out of an id_token.
    ///
    /// The token came straight from Google's endpoint over TLS, so it is read
    /// rather than verified — it is being used to label an account, not to
    /// authenticate anything.
    static func email(fromIDToken token: String) -> String? {
        let parts = token.split(separator: ".")
        guard parts.count >= 2 else { return nil }

        var payload = String(parts[1])
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        // Base64url drops the padding that Data(base64Encoded:) expects.
        while payload.count % 4 != 0 { payload += "=" }

        guard let data = Data(base64Encoded: payload),
              let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
            return nil
        }
        return json["email"] as? String
    }

    // MARK: - PKCE helpers

    static func randomURLSafeString(_ length: Int) -> String {
        var bytes = [UInt8](repeating: 0, count: length)
        _ = SecRandomCopyBytes(kSecRandomDefault, length, &bytes)
        return base64URL(Data(bytes))
    }

    static func codeChallenge(for verifier: String) -> String {
        base64URL(Data(SHA256.hash(data: Data(verifier.utf8))))
    }

    static func base64URL(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    static func formEncode(_ value: String) -> String {
        var allowed = CharacterSet.alphanumerics
        allowed.insert(charactersIn: "-._~")
        return value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
    }
}

/// A single-shot HTTP listener on 127.0.0.1 that captures the `code` parameter
/// from the OAuth redirect and shows the user a plain "you can close this" page.
actor LoopbackListener {
    private var listener: NWListener?
    private var continuation: CheckedContinuation<String, Error>?
    private var finished = false
    private var early: Result<String, Error>?

    func start() async throws -> UInt16 {
        let parameters = NWParameters.tcp
        parameters.allowLocalEndpointReuse = true
        let listener = try NWListener(using: parameters, on: .any)
        self.listener = listener

        listener.newConnectionHandler = { [weak self] connection in
            Task { await self?.handle(connection) }
        }

        return try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<UInt16, Error>) in
            let box = ContinuationBox(continuation)
            listener.stateUpdateHandler = { [weak listener] state in
                switch state {
                case .ready:
                    if let port = listener?.port?.rawValue {
                        box.resume(returning: port)
                    } else {
                        box.resume(throwing: OAuthError("listener has no port"))
                    }
                case .failed(let error):
                    box.resume(throwing: error)
                case .cancelled:
                    box.resume(throwing: OAuthError("listener cancelled"))
                default:
                    break
                }
            }
            listener.start(queue: .global(qos: .userInitiated))
        }
    }

    func awaitCode() async throws -> String {
        if let early, !finished {
            finished = true
            return try early.get()
        }
        return try await withCheckedThrowingContinuation { continuation in
            self.continuation = continuation
            // Nobody should sit at a consent screen for more than five minutes.
            Task { [weak self] in
                try? await Task.sleep(for: .seconds(300))
                await self?.finish(.failure(OAuthError("timed out waiting for the browser redirect")))
            }
        }
    }

    private func handle(_ connection: NWConnection) {
        connection.start(queue: .global(qos: .userInitiated))
        connection.receive(minimumIncompleteLength: 1, maximumLength: 8192) { [weak self] data, _, _, _ in
            guard let data, let request = String(data: data, encoding: .utf8) else {
                connection.cancel()
                return
            }
            Task { await self?.process(request: request, on: connection) }
        }
    }

    private func process(request: String, on connection: NWConnection) {
        let result = Self.parse(requestLine: request)
        let body: String
        switch result {
        case .success:
            body = "<html><body style=\"font-family:-apple-system;padding:3rem;text-align:center\">"
                + "<h2>Omnibox is connected</h2><p>You can close this tab.</p></body></html>"
        case .failure(let error):
            body = "<html><body style=\"font-family:-apple-system;padding:3rem;text-align:center\">"
                + "<h2>Authorization failed</h2><p>\(error.localizedDescription)</p></body></html>"
        }

        let response = """
        HTTP/1.1 200 OK\r
        Content-Type: text/html; charset=utf-8\r
        Content-Length: \(body.utf8.count)\r
        Connection: close\r
        \r
        \(body)
        """
        connection.send(content: Data(response.utf8), completion: .contentProcessed { _ in
            connection.cancel()
        })
        finish(result)
    }

    private func finish(_ result: Result<String, Error>) {
        guard !finished else { return }
        guard let continuation else {
            if early == nil { early = result }
            return
        }
        finished = true
        self.continuation = nil
        continuation.resume(with: result)
    }

    /// Pulls `code` (or `error`) out of "GET /?code=… HTTP/1.1".
    static func parse(requestLine request: String) -> Result<String, Error> {
        guard let line = request.split(separator: "\r\n").first,
              let path = line.split(separator: " ").dropFirst().first,
              let components = URLComponents(string: "http://127.0.0.1\(path)") else {
            return .failure(OAuthError("could not read the redirect request"))
        }
        let items = components.queryItems ?? []
        if let error = items.first(where: { $0.name == "error" })?.value {
            return .failure(OAuthError("the authorization was declined (\(error))"))
        }
        guard let code = items.first(where: { $0.name == "code" })?.value, !code.isEmpty else {
            return .failure(OAuthError("the redirect contained no authorization code"))
        }
        return .success(code)
    }

    func stop() {
        listener?.cancel()
        listener = nil
    }
}

/// Builds the SASL XOAUTH2 initial response shared by IMAP and SMTP.
public enum XOAuth2 {
    public static func initialResponse(user: String, accessToken: String) -> String {
        let payload = "user=\(user)\u{01}auth=Bearer \(accessToken)\u{01}\u{01}"
        return Data(payload.utf8).base64EncodedString()
    }
}
