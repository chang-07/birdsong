import Testing
import Foundation
@testable import OmniboxKit

@Suite("Autodiscovery")
struct AutodiscoveryTests {

    @Test("Known providers resolve without a network call")
    func builtInProviders() {
        let gmail = Autodiscovery.builtIn(for: "someone@gmail.com")
        #expect(gmail?.imapHost == "imap.gmail.com")
        #expect(gmail?.smtpPort == 465)
        #expect(gmail?.supportsOAuth == true)
        #expect(gmail?.requiresAppPassword == true)

        let fastmail = Autodiscovery.builtIn(for: "someone@fastmail.com")
        #expect(fastmail?.smtpHost == "smtp.fastmail.com")

        #expect(Autodiscovery.builtIn(for: "someone@unknown-domain.example") == nil)
    }

    @Test("Providers we cannot send through are flagged, not silently broken")
    func startTLSOnlyProvidersAreFlagged() {
        let icloud = Autodiscovery.builtIn(for: "someone@icloud.com")
        #expect(icloud?.sendingUnavailableReason != nil)
        #expect(icloud?.imapHost == "imap.mail.me.com", "receiving still works")

        let outlook = Autodiscovery.builtIn(for: "someone@outlook.com")
        #expect(outlook?.sendingUnavailableReason != nil)

        #expect(Autodiscovery.builtIn(for: "someone@gmail.com")?.sendingUnavailableReason == nil)
    }

    @Test("Domains are extracted case-insensitively")
    func domainExtraction() {
        #expect(Autodiscovery.domain(of: "Someone@Gmail.COM") == "gmail.com")
        #expect(Autodiscovery.domain(of: "no-at-sign") == "no-at-sign")
    }

    @Test("An autoconfig document yields servers and a resolved username")
    func parsesAutoconfig() throws {
        let xml = """
        <clientConfig version="1.1">
          <emailProvider id="example.com">
            <incomingServer type="imap">
              <hostname>mail.example.com</hostname>
              <port>993</port>
              <socketType>SSL</socketType>
              <username>%EMAILADDRESS%</username>
            </incomingServer>
            <outgoingServer type="smtp">
              <hostname>smtp.example.com</hostname>
              <port>465</port>
              <socketType>SSL</socketType>
              <username>%EMAILLOCALPART%</username>
            </outgoingServer>
          </emailProvider>
        </clientConfig>
        """
        let settings = try #require(
            Autodiscovery.parseAutoconfig(Data(xml.utf8), address: "chang@example.com")
        )
        #expect(settings.imapHost == "mail.example.com")
        #expect(settings.imapPort == 993)
        #expect(settings.smtpHost == "smtp.example.com")
        #expect(settings.username == "chang@example.com", "%EMAILADDRESS% is substituted")
        #expect(settings.sendingUnavailableReason == nil)
    }

    @Test("A STARTTLS-only outgoing server is dropped rather than half-configured")
    func autoconfigStartTLSIsRejected() throws {
        let xml = """
        <clientConfig>
          <emailProvider>
            <incomingServer type="imap">
              <hostname>mail.example.com</hostname><port>993</port><socketType>SSL</socketType>
            </incomingServer>
            <outgoingServer type="smtp">
              <hostname>smtp.example.com</hostname><port>587</port><socketType>STARTTLS</socketType>
            </outgoingServer>
          </emailProvider>
        </clientConfig>
        """
        let settings = try #require(
            Autodiscovery.parseAutoconfig(Data(xml.utf8), address: "chang@example.com")
        )
        #expect(settings.smtpHost == nil, "an unusable server must not be saved")
        #expect(settings.sendingUnavailableReason != nil)
    }

    @Test("A document with no IMAP server yields nothing")
    func autoconfigWithoutIMAP() {
        let xml = "<clientConfig><emailProvider></emailProvider></clientConfig>"
        #expect(Autodiscovery.parseAutoconfig(Data(xml.utf8), address: "a@b.com") == nil)
    }

    @Test("Username templates fall back to the address")
    func usernameTemplates() {
        #expect(Autodiscovery.resolveUsername("%EMAILLOCALPART%", address: "chang@x.com") == "chang")
        #expect(Autodiscovery.resolveUsername(nil, address: "chang@x.com") == "chang@x.com")
    }
}

@Suite("OAuth")
struct OAuthTests {

    @Test("PKCE challenges match the RFC 7636 example")
    func pkceChallenge() {
        // The verifier and expected challenge from RFC 7636 appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"
        #expect(OAuthClient.codeChallenge(for: verifier) == "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM")
    }

    @Test("Generated verifiers are URL-safe and unique")
    func verifierShape() {
        let a = OAuthClient.randomURLSafeString(64)
        let b = OAuthClient.randomURLSafeString(64)
        #expect(a != b)
        for value in [a, b] {
            #expect(!value.contains("+"))
            #expect(!value.contains("/"))
            #expect(!value.contains("="))
        }
    }

    @Test("The XOAUTH2 initial response has the SASL shape both protocols expect")
    func xoauth2Payload() throws {
        let encoded = XOAuth2.initialResponse(user: "me@x.com", accessToken: "TOKEN")
        let decoded = String(decoding: try #require(Data(base64Encoded: encoded)), as: UTF8.self)
        #expect(decoded == "user=me@x.com\u{01}auth=Bearer TOKEN\u{01}\u{01}")
    }

    @Test("The redirect request is parsed for its code")
    func loopbackParsing() throws {
        let request = "GET /?code=abc123&scope=mail HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
        #expect(try LoopbackListener.parse(requestLine: request).get() == "abc123")

        let denied = "GET /?error=access_denied HTTP/1.1\r\n\r\n"
        #expect(throws: (any Error).self) { try LoopbackListener.parse(requestLine: denied).get() }

        let empty = "GET / HTTP/1.1\r\n\r\n"
        #expect(throws: (any Error).self) { try LoopbackListener.parse(requestLine: empty).get() }
    }

    @Test("Form values are percent-encoded")
    func formEncoding() {
        #expect(OAuthClient.formEncode("a b&c=d") == "a%20b%26c%3Dd")
        #expect(OAuthClient.formEncode("plain-value_1.2~3") == "plain-value_1.2~3")
    }

    @Test("Tokens are treated as expired slightly before they really are")
    func tokenExpiry() {
        let live = OAuthTokens(accessToken: "a", refreshToken: nil,
                               expiresAt: Date().addingTimeInterval(600))
        let nearlyDone = OAuthTokens(accessToken: "a", refreshToken: nil,
                                     expiresAt: Date().addingTimeInterval(30))
        #expect(!live.isExpired)
        #expect(nearlyDone.isExpired, "refreshing early avoids dying mid-connection")
    }
}

@Suite("Keychain")
struct KeychainTests {

    @Test("Secrets round-trip and can be deleted")
    func roundTrip() throws {
        let key = "omnibox-test-\(UUID().uuidString)"
        defer { Keychain.delete(key) }

        try Keychain.set("first-value", for: key)
        #expect(Keychain.get(key) == "first-value")

        // Writing again must update rather than fail as a duplicate.
        try Keychain.set("second-value", for: key)
        #expect(Keychain.get(key) == "second-value")

        #expect(Keychain.delete(key))
        #expect(Keychain.get(key) == nil)
    }

    @Test("Missing keys read as nil, and deleting one is not an error")
    func missingKeys() {
        let key = "omnibox-absent-\(UUID().uuidString)"
        #expect(Keychain.get(key) == nil)
        #expect(Keychain.delete(key), "deleting something absent is a no-op, not a failure")
    }

    @Test("Keys are namespaced per account and purpose")
    func keyNaming() {
        #expect(Keychain.key(accountID: "gmail", purpose: .imap) == "gmail.imap")
        #expect(Keychain.key(accountID: "gmail", purpose: .oauthRefresh) == "gmail.oauth-refresh")
        #expect(Keychain.key(accountID: "a", purpose: .imap) != Keychain.key(accountID: "b", purpose: .imap))
    }
}

@Suite("Account configuration")
struct AccountConfigTests {

    @Test("Inline passwords migrate into the keychain and leave the file")
    func migratesInlineSecrets() throws {
        let id = "legacy-\(UUID().uuidString)"
        defer { Keychain.deleteAll(accountID: id) }

        var config = Configuration(accounts: [
            AccountConfig(
                id: id, kind: .imap, label: "Legacy", address: "me@x.com",
                imap: AccountConfig.ServerConfig(host: "imap.x.com", user: "me@x.com", password: "hunter2"),
                smtp: AccountConfig.ServerConfig(host: "smtp.x.com", user: "me@x.com", password: "hunter2")
            )
        ])

        let migrated = config.migrateSecretsToKeychain()
        #expect(migrated)
        #expect(config.accounts[0].imap?.password == nil, "the file must not keep the secret")
        #expect(config.accounts[0].smtp?.password == nil)
        #expect(Keychain.get(Keychain.key(accountID: id, purpose: .imap)) == "hunter2")
        #expect(Keychain.get(Keychain.key(accountID: id, purpose: .smtp)) == "hunter2")

        let secondPass = config.migrateSecretsToKeychain()
        #expect(!secondPass, "a second pass has nothing to do")
    }

    @Test("A saved configuration contains no secrets")
    func writtenFileHasNoSecrets() throws {
        let url = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("omnibox-cfg-\(UUID().uuidString)/config.json")
        defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }

        let config = Configuration(accounts: [
            AccountConfig(
                id: "gmail", kind: .imap, label: "Gmail", address: "me@gmail.com", auth: .oauth,
                imap: AccountConfig.ServerConfig(host: "imap.gmail.com", user: "me@gmail.com"),
                oauthClientID: "client-id.apps.googleusercontent.com"
            )
        ])
        try config.write(to: url)

        let text = try String(contentsOf: url, encoding: .utf8)
        #expect(!text.contains("password"))
        #expect(text.contains("client-id"), "non-secret settings are still written")

        let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
        #expect((attributes[.posixPermissions] as? NSNumber)?.int16Value == 0o600)
    }

    @Test("Accounts without SMTP report themselves as receive-only")
    func canSendReflectsConfiguration() {
        let readOnly = AccountConfig(
            id: "icloud", kind: .imap, label: "iCloud", address: "me@icloud.com",
            imap: AccountConfig.ServerConfig(host: "imap.mail.me.com", user: "me")
        )
        #expect(!readOnly.canSend)

        let full = AccountConfig(
            id: "gmail", kind: .imap, label: "Gmail", address: "me@gmail.com",
            imap: AccountConfig.ServerConfig(host: "imap.gmail.com", user: "me"),
            smtp: AccountConfig.ServerConfig(host: "smtp.gmail.com", user: "me")
        )
        #expect(full.canSend)
        #expect(AccountConfig(id: "m", kind: .matrix, label: "M", address: "@m:x").canSend)
    }

    @Test("Generated account ids are stable and filesystem-safe")
    func accountIDs() {
        let id = AccountConfig.makeID(label: "gmail.com", address: "Some.One+tag@Gmail.com")
        #expect(id == AccountConfig.makeID(label: "gmail.com", address: "Some.One+tag@Gmail.com"))
        #expect(!id.contains("@"))
        #expect(!id.contains("+"))
        #expect(id == id.lowercased())
    }

    @Test("Password accounts refuse to resolve when nothing is stored")
    func missingCredentialIsAClearError() async {
        let config = AccountConfig(
            id: "empty-\(UUID().uuidString)", kind: .imap, label: "Empty", address: "me@x.com",
            imap: AccountConfig.ServerConfig(host: "imap.x.com", user: "me@x.com")
        )
        let resolver = CredentialResolver(config: config)
        await #expect(throws: ConnectorError.self) {
            _ = try await resolver.imapAuth()
        }
    }

    @Test("An inline password is still honoured for older configurations")
    func inlinePasswordStillWorks() async throws {
        let config = AccountConfig(
            id: "inline", kind: .imap, label: "Inline", address: "me@x.com",
            imap: AccountConfig.ServerConfig(host: "imap.x.com", user: "me@x.com", password: "secret")
        )
        let auth = try await CredentialResolver(config: config).imapAuth()
        #expect(auth.username == "me@x.com")
        guard case .password(let value) = auth.secret else {
            Issue.record("expected a password secret")
            return
        }
        #expect(value == "secret")
    }
}

@Suite("Google sign-in")
struct GoogleSignInTests {

    @Test("The signed-in address is read from the id_token")
    func extractsEmailFromIDToken() {
        // A base64url JWT payload with no padding, as Google issues them.
        let payload = #"{"email":"chang@gmail.com","email_verified":true,"sub":"1234"}"#
        let encoded = Data(payload.utf8).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        let token = "header.\(encoded).signature"

        #expect(OAuthClient.email(fromIDToken: token) == "chang@gmail.com")
    }

    @Test("Malformed id_tokens yield nothing rather than crashing")
    func malformedIDTokens() {
        #expect(OAuthClient.email(fromIDToken: "not-a-jwt") == nil)
        #expect(OAuthClient.email(fromIDToken: "one.two") == nil)
        #expect(OAuthClient.email(fromIDToken: "a.!!!not-base64!!!.c") == nil)
        #expect(OAuthClient.email(fromIDToken: "") == nil)
    }

    @Test("The scope requests mail access and the address together")
    func googleScopes() {
        #expect(OAuthProvider.google.scope.contains("https://mail.google.com/"))
        #expect(OAuthProvider.google.scope.contains("email"),
                "without this the user would have to type their address")
    }

    @Test("Client credentials round-trip and can be forgotten")
    func appCredentials() {
        let originalID = GoogleAppCredentials.clientID
        let originalSecret = GoogleAppCredentials.clientSecret
        defer {
            GoogleAppCredentials.clientID = originalID
            GoogleAppCredentials.clientSecret = originalSecret
        }

        GoogleAppCredentials.clientID = "test.apps.googleusercontent.com"
        GoogleAppCredentials.clientSecret = "test-secret"
        #expect(GoogleAppCredentials.isConfigured)
        #expect(GoogleAppCredentials.clientID == "test.apps.googleusercontent.com")
        #expect(GoogleAppCredentials.clientSecret == "test-secret")

        GoogleAppCredentials.forget()
        #expect(!GoogleAppCredentials.isConfigured)
        #expect(GoogleAppCredentials.clientSecret == nil,
                "the secret must leave the keychain, not just the defaults")
    }
}
