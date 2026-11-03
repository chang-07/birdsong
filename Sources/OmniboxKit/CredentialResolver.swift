import Foundation

/// A credential ready to hand to a protocol client.
public enum ResolvedSecret: Sendable {
    case password(String)
    case accessToken(String)
}

public struct ResolvedAuth: Sendable {
    public let username: String
    public let secret: ResolvedSecret
}

/// Fetches the right credential for an account, refreshing OAuth access tokens
/// on demand and caching them until they are close to expiry.
///
/// The connectors never see the keychain or the OAuth endpoints; they ask for
/// an auth and get one.
public actor CredentialResolver {
    private let config: AccountConfig
    private var cachedTokens: OAuthTokens?

    public init(config: AccountConfig) {
        self.config = config
    }

    public func imapAuth() async throws -> ResolvedAuth {
        guard let imap = config.imap else {
            throw ConnectorError("account \"\(config.label)\" has no IMAP settings")
        }
        return try await auth(user: imap.user, inlinePassword: imap.password, purpose: .imap)
    }

    public func smtpAuth() async throws -> ResolvedAuth {
        guard let smtp = config.smtp else {
            throw ConnectorError("account \"\(config.label)\" has no SMTP settings")
        }
        return try await auth(user: smtp.user, inlinePassword: smtp.password, purpose: .smtp)
    }

    private func auth(
        user: String, inlinePassword: String?, purpose: Keychain.Purpose
    ) async throws -> ResolvedAuth {
        switch config.authMethod {
        case .password:
            if let inlinePassword, !inlinePassword.isEmpty {
                return ResolvedAuth(username: user, secret: .password(inlinePassword))
            }
            guard let stored = Keychain.get(Keychain.key(accountID: config.id, purpose: purpose)),
                  !stored.isEmpty else {
                throw ConnectorError(
                    "no password saved for \"\(config.label)\" — open Accounts and sign in again"
                )
            }
            return ResolvedAuth(username: user, secret: .password(stored))

        case .oauth:
            let token = try await accessToken()
            return ResolvedAuth(username: user, secret: .accessToken(token))
        }
    }

    /// Returns a live access token, refreshing it when the cached one is stale.
    private func accessToken() async throws -> String {
        if let cachedTokens, !cachedTokens.isExpired {
            return cachedTokens.accessToken
        }

        guard let clientID = config.oauthClientID else {
            throw ConnectorError("account \"\(config.label)\" has no OAuth client id")
        }
        guard let refreshToken = Keychain.get(
            Keychain.key(accountID: config.id, purpose: .oauthRefresh)
        ) else {
            throw ConnectorError(
                "\"\(config.label)\" is not signed in — open Accounts and reconnect"
            )
        }

        let clientSecret = Keychain.get(Keychain.key(accountID: config.id, purpose: .oauthClientSecret))
        let client = OAuthClient(
            provider: .named(config.oauthProvider), clientID: clientID, clientSecret: clientSecret)
        let tokens = try await client.refresh(refreshToken: refreshToken)
        cachedTokens = tokens

        // Google rotates refresh tokens occasionally; persist a new one.
        if let rotated = tokens.refreshToken, rotated != refreshToken {
            try? Keychain.set(rotated, for: Keychain.key(accountID: config.id, purpose: .oauthRefresh))
        }
        return tokens.accessToken
    }
}
