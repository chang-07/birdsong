import Testing
import Foundation
import CryptoKit
@testable import OmniboxKit

@Suite("Secret storage (SSSS)")
struct SecretStorageTests {

    /// Builds a valid recovery key for a known 32-byte secret, the way a
    /// client would issue one: header, key, parity byte, base58.
    private func makeRecoveryKey(for key: [UInt8]) -> String {
        var bytes: [UInt8] = [0x8B, 0x01] + key
        bytes.append(bytes.reduce(0, ^))
        return SecretStorage.base58Encode(bytes)
    }

    @Test("A recovery key round-trips through encode and decode")
    func recoveryKeyRoundTrip() throws {
        let key = [UInt8](repeating: 0xA7, count: 32)
        let encoded = makeRecoveryKey(for: key)
        let decoded = try SecretStorage.decodeRecoveryKey(encoded)
        #expect(decoded == Data(key))
    }

    @Test("Whitespace and grouping in a typed key are ignored")
    func recoveryKeyToleratesFormatting() throws {
        let key = (0..<32).map { UInt8($0) }
        let encoded = makeRecoveryKey(for: key)
        let spaced = stride(from: 0, to: encoded.count, by: 4).map { start -> String in
            let s = encoded.index(encoded.startIndex, offsetBy: start)
            let e = encoded.index(s, offsetBy: 4, limitedBy: encoded.endIndex) ?? encoded.endIndex
            return String(encoded[s..<e])
        }.joined(separator: " ")
        #expect(try SecretStorage.decodeRecoveryKey(spaced) == Data(key))
    }

    @Test("Corruption is caught by the parity byte")
    func recoveryKeyParity() throws {
        let key = (0..<32).map { UInt8($0 &* 3) }
        var encoded = Array(makeRecoveryKey(for: key))
        // Swap one character for another valid base58 character.
        encoded[10] = encoded[10] == "3" ? "4" : "3"
        #expect(throws: (any Error).self) {
            _ = try SecretStorage.decodeRecoveryKey(String(encoded))
        }
    }

    @Test("Nonsense input is rejected with a readable error")
    func recoveryKeyGarbage() {
        #expect(throws: (any Error).self) { _ = try SecretStorage.decodeRecoveryKey("hello world") }
        #expect(throws: (any Error).self) { _ = try SecretStorage.decodeRecoveryKey("O0Il") }
        #expect(throws: (any Error).self) { _ = try SecretStorage.decodeRecoveryKey("") }
    }

    @Test("Secrets encrypt and decrypt symmetrically, keyed by name")
    func secretRoundTrip() throws {
        let storageKey = Data((0..<32).map { UInt8($0 ^ 0x5C) })
        let plaintext = Data("the megolm backup seed".utf8)
        let name = "m.megolm_backup.v1"

        // Encrypt the way a client writing account data would.
        let (aesKey, hmacKey) = SecretStorage.deriveKeys(storageKey: storageKey, name: name)
        let iv = Data((0..<16).map { UInt8($0 &+ 40) })
        let ciphertext = try SecretStorage.aesCTR(data: plaintext, key: aesKey, iv: iv)
        let mac = Data(HMAC<SHA256>.authenticationCode(for: ciphertext, using: SymmetricKey(data: hmacKey)))

        let secret = SecretStorage.EncryptedSecret(
            iv: SecretStorage.encodeBase64(iv),
            ciphertext: SecretStorage.encodeBase64(ciphertext),
            mac: SecretStorage.encodeBase64(mac)
        )
        let decrypted = try SecretStorage.decryptSecret(secret, name: name, storageKey: storageKey)
        #expect(decrypted == plaintext)
    }

    @Test("A wrong key fails the MAC, not silently produces garbage")
    func wrongKeyFailsMAC() throws {
        let rightKey = Data(repeating: 0x11, count: 32)
        let wrongKey = Data(repeating: 0x22, count: 32)
        let name = "m.megolm_backup.v1"

        let (aesKey, hmacKey) = SecretStorage.deriveKeys(storageKey: rightKey, name: name)
        let iv = Data(repeating: 7, count: 16)
        let ciphertext = try SecretStorage.aesCTR(data: Data("secret".utf8), key: aesKey, iv: iv)
        let mac = Data(HMAC<SHA256>.authenticationCode(for: ciphertext, using: SymmetricKey(data: hmacKey)))

        let secret = SecretStorage.EncryptedSecret(
            iv: SecretStorage.encodeBase64(iv),
            ciphertext: SecretStorage.encodeBase64(ciphertext),
            mac: SecretStorage.encodeBase64(mac)
        )
        #expect(throws: (any Error).self) {
            _ = try SecretStorage.decryptSecret(secret, name: name, storageKey: wrongKey)
        }
    }

    @Test("The legacy base64-MAC variant is also accepted")
    func legacyMACVariant() throws {
        let storageKey = Data(repeating: 0x33, count: 32)
        let name = "m.cross_signing.master"
        let plaintext = Data("legacy client secret".utf8)

        let (aesKey, hmacKey) = SecretStorage.deriveKeys(storageKey: storageKey, name: name)
        let iv = Data(repeating: 9, count: 16)
        let ciphertext = try SecretStorage.aesCTR(data: plaintext, key: aesKey, iv: iv)
        // MAC over the base64 text, as old matrix-js-sdk wrote it.
        let legacyMac = Data(HMAC<SHA256>.authenticationCode(
            for: Data(SecretStorage.encodeBase64(ciphertext).utf8),
            using: SymmetricKey(data: hmacKey)
        ))

        let secret = SecretStorage.EncryptedSecret(
            iv: SecretStorage.encodeBase64(iv),
            ciphertext: SecretStorage.encodeBase64(ciphertext),
            mac: SecretStorage.encodeBase64(legacyMac)
        )
        #expect(try SecretStorage.decryptSecret(secret, name: name, storageKey: storageKey) == plaintext)
    }

    @Test("The spec key-check accepts the right key and rejects a wrong one")
    func keyCheck() throws {
        let storageKey = Data((0..<32).map { UInt8(255 - $0) })

        // Produce the key-check the way a client setting up SSSS would.
        let (aesKey, hmacKey) = SecretStorage.deriveKeys(storageKey: storageKey, name: "")
        let iv = Data((0..<16).map { UInt8($0 &* 5) })
        let ciphertext = try SecretStorage.aesCTR(data: Data(repeating: 0, count: 32), key: aesKey, iv: iv)
        let mac = Data(HMAC<SHA256>.authenticationCode(for: ciphertext, using: SymmetricKey(data: hmacKey)))

        let ivText = SecretStorage.encodeBase64(iv)
        let macText = SecretStorage.encodeBase64(mac)

        #expect(SecretStorage.verifyKey(storageKey, iv: ivText, mac: macText))
        #expect(!SecretStorage.verifyKey(Data(repeating: 1, count: 32), iv: ivText, mac: macText))
    }

    @Test("Base64 variants all decode: padded, unpadded, url-safe")
    func base64Variants() {
        let data = Data([0xFB, 0xEF, 0xBE, 0x01, 0x02])
        let padded = data.base64EncodedString()
        let unpadded = padded.replacingOccurrences(of: "=", with: "")
        let urlSafe = unpadded
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")

        #expect(SecretStorage.decodeBase64(padded) == data)
        #expect(SecretStorage.decodeBase64(unpadded) == data)
        #expect(SecretStorage.decodeBase64(urlSafe) == data)
    }

    @Test("Passphrase derivation is deterministic and salt-sensitive")
    func passphraseDerivation() {
        let a = SecretStorage.keyFromPassphrase("correct horse", salt: "salt1", iterations: 1000)
        let b = SecretStorage.keyFromPassphrase("correct horse", salt: "salt1", iterations: 1000)
        let c = SecretStorage.keyFromPassphrase("correct horse", salt: "salt2", iterations: 1000)
        #expect(a == b)
        #expect(a != c)
        #expect(a.count == 32)
    }
}
