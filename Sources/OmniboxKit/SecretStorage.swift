import Foundation
import CryptoKit
import CommonCrypto

/// Matrix secret storage (SSSS) — the client-side vault that a recovery code
/// unlocks.
///
/// The recovery code a homeserver hands out at signup is not the backup key
/// itself: it is the secret-storage key. The megolm backup key (and the
/// cross-signing keys) live encrypted in account data, and this implements the
/// spec's m.secret_storage.v1.aes-hmac-sha2 scheme to get them out:
/// HKDF-SHA256 per secret name, AES-256-CTR, HMAC-SHA256.
public enum SecretStorage {

    public struct SecretStorageError: LocalizedError {
        public let message: String
        public init(_ message: String) { self.message = message }
        public var errorDescription: String? { message }
    }

    // MARK: - Recovery keys

    /// Decode a spec recovery key: base58 of 0x8B 0x01 ‖ key ‖ parity, shown
    /// to users in groups of four ("EsTc 9QNu …").
    public static func decodeRecoveryKey(_ input: String) throws -> Data {
        let cleaned = input.filter { !$0.isWhitespace }
        guard !cleaned.isEmpty else { throw SecretStorageError("the recovery key is empty") }

        guard var bytes = base58Decode(cleaned) else {
            throw SecretStorageError("that does not look like a recovery key (base58 decode failed)")
        }
        guard bytes.count == 35 else {
            throw SecretStorageError("a recovery key decodes to 35 bytes, this one is \(bytes.count)")
        }
        guard bytes[0] == 0x8B, bytes[1] == 0x01 else {
            throw SecretStorageError("the recovery key header is wrong — check for typos")
        }
        guard bytes.reduce(0, ^) == 0 else {
            throw SecretStorageError("the recovery key failed its checksum — check for typos")
        }
        bytes.removeFirst(2)
        bytes.removeLast()
        return Data(bytes)
    }

    /// Derive an SSSS key from a passphrase, for vaults set up with one
    /// (m.pbkdf2, SHA-512).
    public static func keyFromPassphrase(_ passphrase: String, salt: String, iterations: Int) -> Data {
        var derived = [UInt8](repeating: 0, count: 32)
        let saltBytes = Array(salt.utf8)
        let passBytes = Array(passphrase.utf8)
        passBytes.withUnsafeBufferPointer { pass in
            saltBytes.withUnsafeBufferPointer { salt in
                _ = CCKeyDerivationPBKDF(
                    CCPBKDFAlgorithm(kCCPBKDF2),
                    pass.baseAddress.map { UnsafeRawPointer($0).assumingMemoryBound(to: Int8.self) }, pass.count,
                    salt.baseAddress, salt.count,
                    CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA512), UInt32(clamping: iterations),
                    &derived, derived.count
                )
            }
        }
        return Data(derived)
    }

    // MARK: - aes-hmac-sha2

    public struct EncryptedSecret {
        public let iv: String
        public let ciphertext: String
        public let mac: String

        public init?(json: [String: Any]) {
            guard let iv = json["iv"] as? String,
                  let ciphertext = json["ciphertext"] as? String,
                  let mac = json["mac"] as? String else { return nil }
            self.iv = iv
            self.ciphertext = ciphertext
            self.mac = mac
        }

        public init(iv: String, ciphertext: String, mac: String) {
            self.iv = iv
            self.ciphertext = ciphertext
            self.mac = mac
        }
    }

    /// Decrypt one secret. `name` is the account-data type the secret lives
    /// under (e.g. "m.megolm_backup.v1") — the HKDF info, so every secret gets
    /// its own key pair.
    public static func decryptSecret(
        _ secret: EncryptedSecret, name: String, storageKey: Data
    ) throws -> Data {
        let (aesKey, hmacKey) = deriveKeys(storageKey: storageKey, name: name)

        guard let iv = decodeBase64(secret.iv), iv.count == 16 else {
            throw SecretStorageError("the secret's IV is malformed")
        }
        guard let ciphertext = decodeBase64(secret.ciphertext) else {
            throw SecretStorageError("the secret's ciphertext is malformed")
        }
        guard let mac = decodeBase64(secret.mac) else {
            throw SecretStorageError("the secret's MAC is malformed")
        }

        // The spec MACs the raw ciphertext; historic matrix-js-sdk MAC'd its
        // base64 form. Accept either, so vaults written by older clients open.
        let rawMac = HMAC<SHA256>.authenticationCode(for: ciphertext, using: SymmetricKey(data: hmacKey))
        let legacyMac = HMAC<SHA256>.authenticationCode(
            for: Data(secret.ciphertext.utf8), using: SymmetricKey(data: hmacKey)
        )
        guard Data(rawMac) == mac || Data(legacyMac) == mac else {
            throw SecretStorageError("the recovery key does not match this secret (MAC check failed)")
        }

        return try aesCTR(data: ciphertext, key: aesKey, iv: iv)
    }

    /// The spec's key-check: the key description carries iv+mac of 32 zero
    /// bytes encrypted under the *unnamed* derivation. Confirms a recovery key
    /// before anything real is attempted with it.
    public static func verifyKey(_ storageKey: Data, iv: String, mac: String) -> Bool {
        let (aesKey, hmacKey) = deriveKeys(storageKey: storageKey, name: "")
        guard let ivData = decodeBase64(iv), ivData.count == 16 else { return false }

        guard let ciphertext = try? aesCTR(
            data: Data(repeating: 0, count: 32), key: aesKey, iv: ivData
        ) else { return false }

        let computed = Data(HMAC<SHA256>.authenticationCode(
            for: ciphertext, using: SymmetricKey(data: hmacKey)
        ))
        let legacy = Data(HMAC<SHA256>.authenticationCode(
            for: Data(encodeBase64(ciphertext).utf8), using: SymmetricKey(data: hmacKey)
        ))
        guard let expected = decodeBase64(mac) else { return false }
        return computed == expected || legacy == expected
    }

    static func deriveKeys(storageKey: Data, name: String) -> (aes: Data, hmac: Data) {
        let derived = HKDF<SHA256>.deriveKey(
            inputKeyMaterial: SymmetricKey(data: storageKey),
            salt: Data(repeating: 0, count: 32),
            info: Data(name.utf8),
            outputByteCount: 64
        )
        let bytes = derived.withUnsafeBytes { Data($0) }
        return (bytes.prefix(32), bytes.suffix(32))
    }

    /// AES-256-CTR. CryptoKit only offers GCM, so this drops to CommonCrypto.
    static func aesCTR(data: Data, key: Data, iv: Data) throws -> Data {
        var output = Data(count: data.count + kCCBlockSizeAES128)
        var moved = 0
        var cryptor: CCCryptorRef?

        let create = key.withUnsafeBytes { keyPtr in
            iv.withUnsafeBytes { ivPtr in
                CCCryptorCreateWithMode(
                    CCOperation(kCCEncrypt), // CTR: encrypt and decrypt are identical
                    CCMode(kCCModeCTR), CCAlgorithm(kCCAlgorithmAES),
                    CCPadding(ccNoPadding),
                    ivPtr.baseAddress, keyPtr.baseAddress, key.count,
                    nil, 0, 0, 0, &cryptor
                )
            }
        }
        guard create == kCCSuccess, let cryptor else {
            throw SecretStorageError("could not initialise AES-CTR")
        }
        defer { CCCryptorRelease(cryptor) }

        let outputCount = output.count
        let status = data.withUnsafeBytes { input in
            output.withUnsafeMutableBytes { out in
                CCCryptorUpdate(
                    cryptor, input.baseAddress, data.count,
                    out.baseAddress, outputCount, &moved
                )
            }
        }
        guard status == kCCSuccess else {
            throw SecretStorageError("AES-CTR failed (\(status))")
        }
        return output.prefix(moved)
    }

    // MARK: - Encodings

    /// Account data mixes padded, unpadded, and url-safe base64 freely.
    public static func decodeBase64(_ text: String) -> Data? {
        var normalized = text
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        while normalized.count % 4 != 0 { normalized += "=" }
        return Data(base64Encoded: normalized)
    }

    public static func encodeBase64(_ data: Data) -> String {
        data.base64EncodedString().replacingOccurrences(of: "=", with: "")
    }

    static let base58Alphabet = Array("123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz")

    static func base58Decode(_ input: String) -> [UInt8]? {
        var result = [UInt8]()
        for character in input {
            guard let digit = base58Alphabet.firstIndex(of: character) else { return nil }
            var carry = digit
            for index in result.indices.reversed() {
                carry += 58 * Int(result[index])
                result[index] = UInt8(carry & 0xFF)
                carry >>= 8
            }
            while carry > 0 {
                result.insert(UInt8(carry & 0xFF), at: 0)
                carry >>= 8
            }
        }
        // Leading '1's encode leading zero bytes.
        for character in input {
            if character == "1" { result.insert(0, at: 0) } else { break }
        }
        return result
    }

    static func base58Encode(_ bytes: [UInt8]) -> String {
        var digits = [Int]()
        for byte in bytes {
            var carry = Int(byte)
            for index in digits.indices {
                carry += digits[index] << 8
                digits[index] = carry % 58
                carry /= 58
            }
            while carry > 0 {
                digits.append(carry % 58)
                carry /= 58
            }
        }
        var text = ""
        for byte in bytes {
            if byte == 0 { text += "1" } else { break }
        }
        for digit in digits.reversed() {
            text.append(base58Alphabet[digit])
        }
        return text
    }
}
