import Testing
import Foundation
import MatrixSDKCrypto

/// Proves the vendored Rust crypto actually runs, not merely links.
///
/// Matrix E2EE is Olm plus Megolm; this is the same implementation Element
/// ships, built for macOS. If these fail, the crypto layer is not usable and
/// encrypted rooms cannot be read.
@Suite("Matrix crypto")
struct CryptoSmokeTests {

    private func makeMachine() throws -> (OlmMachine, URL) {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("omnibox-crypto-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let machine = try OlmMachine(
            userId: "@test:example.org", deviceId: "OMNIBOXTEST",
            path: directory.path, passphrase: nil
        )
        return (machine, directory)
    }

    @Test("An Olm machine starts and produces device identity keys")
    func createsIdentityKeys() throws {
        let (machine, directory) = try makeMachine()
        defer { try? FileManager.default.removeItem(at: directory) }

        let keys = machine.identityKeys()
        #expect(keys["curve25519"]?.isEmpty == false, "no Curve25519 key means no Olm sessions")
        #expect(keys["ed25519"]?.isEmpty == false, "no Ed25519 key means nothing can be signed")
        #expect(machine.deviceId() == "OMNIBOXTEST")
    }

    @Test("A fresh machine asks to publish its keys")
    func emitsOutgoingRequests() throws {
        let (machine, directory) = try makeMachine()
        defer { try? FileManager.default.removeItem(at: directory) }

        // Until these are performed and marked sent, nobody can encrypt to us.
        let requests = try machine.outgoingRequests()
        #expect(!requests.isEmpty, "a new device must upload its keys")
    }

    @Test("Identity survives a restart on the same store")
    func persistsAcrossRestarts() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("omnibox-crypto-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let first = try OlmMachine(userId: "@test:example.org", deviceId: "OMNIBOXTEST",
                                   path: directory.path, passphrase: nil)
        let original = first.identityKeys()

        // A new device identity on every launch would orphan every room key.
        let second = try OlmMachine(userId: "@test:example.org", deviceId: "OMNIBOXTEST",
                                    path: directory.path, passphrase: nil)
        #expect(second.identityKeys() == original)
    }

    @Test("Decrypting without the room key fails cleanly rather than crashing")
    func missingRoomKeyIsAnError() throws {
        let (machine, directory) = try makeMachine()
        defer { try? FileManager.default.removeItem(at: directory) }

        let event = """
        {"type":"m.room.encrypted","event_id":"$x","sender":"@other:example.org",
         "origin_server_ts":1700000000000,
         "content":{"algorithm":"m.megolm.v1.aes-sha2","ciphertext":"AAAA",
                    "sender_key":"key","session_id":"sess","device_id":"DEV"}}
        """
        #expect(throws: (any Error).self) {
            _ = try machine.decryptRoomEvent(
                event: event, roomId: "!room:example.org",
                handleVerificationEvents: false, strictShields: false,
                decryptionSettings: DecryptionSettings(senderDeviceTrustRequirement: .untrusted)
            )
        }
    }
}
