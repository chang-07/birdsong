import Foundation
import Security

/// Credential storage.
///
/// Named `Keychain` for history, but the default backend is a `0600` file
/// store beside the rest of the app's private material. The reason is
/// practical: an ad-hoc signed bundle gets a new code identity on every
/// rebuild, and the macOS keychain then treats items created by the previous
/// build as belonging to a different app — a fresh authorization prompt on
/// every launch during development, and the source of several silent losses
/// (backup key, tokens) earlier in this project.
///
/// The keychain is still read once per key, so secrets created by an earlier
/// build migrate forward on first access rather than forcing a re-login. Set
/// OMNIBOX_USE_KEYCHAIN=1 to write to the keychain too, for a properly signed
/// release build where its protection is real and its ACLs are stable.
public enum Keychain {
    public static let service = "com.omnibox.app"

    public struct KeychainError: LocalizedError {
        public let status: OSStatus
        public let operation: String
        public var errorDescription: String? {
            let message = SecCopyErrorMessageString(status, nil) as String? ?? "status \(status)"
            return "secret store \(operation) failed: \(message)"
        }
    }

    public enum Purpose: String, Sendable {
        case imap
        case smtp
        case matrix
        case matrixToken = "matrix-token"
        case oauthRefresh = "oauth-refresh"
        case oauthClientSecret = "oauth-client-secret"
        case backupKey = "backup-key"
    }

    public static func key(accountID: String, purpose: Purpose) -> String {
        "\(accountID).\(purpose.rawValue)"
    }

    private static let useKeychain = ProcessInfo.processInfo.environment["OMNIBOX_USE_KEYCHAIN"] == "1"

    private static let directory: URL = {
        let base = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
        let url = base.appendingPathComponent("Omnibox/secrets")
        try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        // The directory itself is owner-only, belt to the per-file braces.
        try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
        return url
    }()

    /// Keys already checked against the keychain, so a one-time migration read
    /// does not repeat on every access.
    private final class MigrationTracker: @unchecked Sendable {
        private let lock = NSLock()
        private var seen: Set<String> = []
        /// Returns true the first time a key is seen, false thereafter.
        func claim(_ key: String) -> Bool {
            lock.lock(); defer { lock.unlock() }
            return seen.insert(key).inserted
        }
    }
    private static let migration = MigrationTracker()

    // MARK: - API

    public static func set(_ value: String, for key: String) throws {
        try writeFile(value, for: key)
        if useKeychain { try? keychainSet(value, for: key) }
    }

    public static func get(_ key: String) -> String? {
        if let value = readFile(key) { return value }

        // Not in the file store yet — an earlier build may have left it in the
        // keychain. Read it once, copy it forward, and never look again.
        guard migration.claim(key), let migratedValue = keychainGet(key) else { return nil }

        try? writeFile(migratedValue, for: key)
        return migratedValue
    }

    @discardableResult
    public static func delete(_ key: String) -> Bool {
        let url = fileURL(for: key)
        try? FileManager.default.removeItem(at: url)
        _ = keychainDelete(key)
        return true
    }

    public static func deleteAll(accountID: String) {
        for purpose in [Purpose.imap, .smtp, .matrix, .matrixToken, .oauthRefresh,
                        .oauthClientSecret, .backupKey] {
            delete(key(accountID: accountID, purpose: purpose))
        }
    }

    // MARK: - File backend

    private static func fileURL(for key: String) -> URL {
        // Keys are already filesystem-safe (alphanumerics, dots, dashes), but
        // guard against a stray separator regardless.
        let safe = key.replacingOccurrences(of: "/", with: "_")
        return directory.appendingPathComponent(safe)
    }

    private static func writeFile(_ value: String, for key: String) throws {
        let url = fileURL(for: key)
        try Data(value.utf8).write(to: url, options: [.atomic, .completeFileProtection])
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
    }

    private static func readFile(_ key: String) -> String? {
        guard let data = try? Data(contentsOf: fileURL(for: key)) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    // MARK: - Keychain backend (migration source, optional write target)

    private static func keychainSet(_ value: String, for key: String) throws {
        let data = Data(value.utf8)
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: key,
        ]
        let update: [String: Any] = [kSecValueData as String: data]
        let updateStatus = SecItemUpdate(query as CFDictionary, update as CFDictionary)
        if updateStatus == errSecSuccess { return }
        guard updateStatus == errSecItemNotFound else {
            throw KeychainError(status: updateStatus, operation: "update")
        }
        var insert = query
        insert[kSecValueData as String] = data
        insert[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlock
        let addStatus = SecItemAdd(insert as CFDictionary, nil)
        guard addStatus == errSecSuccess else {
            throw KeychainError(status: addStatus, operation: "add")
        }
    }

    private static func keychainGet(_ key: String) -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: key,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess,
              let data = item as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    @discardableResult
    private static func keychainDelete(_ key: String) -> Bool {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: key,
        ]
        let status = SecItemDelete(query as CFDictionary)
        return status == errSecSuccess || status == errSecItemNotFound
    }
}
