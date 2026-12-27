import BirdsongCore
import Foundation
import Security

/// The Rust core's `KeyStore` on the iOS Keychain. It holds the device identity and
/// the link keys to the Mac, nothing else.
///
/// Items are generic passwords under one service name, readable after the first
/// unlock (so background sync works) and never synced to iCloud or restored to
/// another device (`ThisDeviceOnly`).
final class KeychainKeyStore: KeyStore, @unchecked Sendable {
    private let service: String

    init(service: String = "work.chang.birdsong.ios.sync") {
        self.service = service
    }

    private func query(_ key: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: service,
         kSecAttrAccount as String: key]
    }

    func load(key: String) throws -> Data? {
        var q = query(key)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        let status = SecItemCopyMatching(q as CFDictionary, &out)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw Self.error("read", key, status) }
        return out as? Data
    }

    func store(key: String, value: Data) throws {
        let attributes: [String: Any] = [
            kSecValueData as String: value,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let status = SecItemUpdate(query(key) as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            let add = query(key).merging(attributes) { _, new in new }
            let added = SecItemAdd(add as CFDictionary, nil)
            guard added == errSecSuccess else { throw Self.error("save", key, added) }
            return
        }
        guard status == errSecSuccess else { throw Self.error("save", key, status) }
    }

    func remove(key: String) throws {
        let status = SecItemDelete(query(key) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw Self.error("delete", key, status) }
    }

    private static func error(_ action: String, _ key: String, _ status: OSStatus) -> MobileError {
        let text = SecCopyErrorMessageString(status, nil) as String? ?? "OSStatus \(status)"
        return MobileError.Keychain(message: "could not \(action) \(key): \(text)")
    }
}
