import Foundation
import MatrixSDKCrypto

/// The encryption half of the Matrix client.
///
/// Wraps the Olm machine and, crucially, the request loop it depends on: the
/// machine does not talk to the network itself. It emits requests — publish my
/// device keys, fetch those users' keys, send this to-device message — and
/// expects the client to perform them and report back. Skip that loop and
/// nothing ever decrypts, with no error to explain why.
public actor MatrixCrypto {
    private let machine: OlmMachine
    private let userID: String
    private let deviceID: String

    /// Performs an HTTP call on behalf of the crypto machine.
    /// Returns the raw response body, which is fed back verbatim.
    public typealias RequestPerformer = @Sendable (
        _ method: String, _ path: String, _ body: String
    ) async throws -> String

    private let perform: RequestPerformer
    /// Sessions whose keys were already requested this run, so a room full of
    /// locked events does not fire the same request per event per pass.
    private var requestedSessions: Set<String> = []

    public init(
        userID: String, deviceID: String, storeDirectory: URL, perform: @escaping RequestPerformer
    ) throws {
        try FileManager.default.createDirectory(
            at: storeDirectory, withIntermediateDirectories: true
        )
        self.userID = userID
        self.deviceID = deviceID
        self.perform = perform
        self.machine = try OlmMachine(
            userId: userID, deviceId: deviceID, path: storeDirectory.path, passphrase: nil
        )
        CryptoLog.write("machine ready for \(userID) device=\(deviceID)")
        CryptoLog.write("identity keys: \(self.machine.identityKeys())")
    }

    /// The encryption-relevant slice of a sync response.
    ///
    /// Taken apart by the caller because a `[String: Any]` cannot cross an
    /// actor boundary; these pieces are all Sendable.
    public struct SyncSlice: Sendable {
        public var toDeviceEventsJSON: String
        public var changedDevices: [String]
        public var leftDevices: [String]
        public var oneTimeKeyCounts: [String: Int]
        public var unusedFallbackKeys: [String]?
        public var nextBatch: String

        public init(
            toDeviceEventsJSON: String, changedDevices: [String], leftDevices: [String],
            oneTimeKeyCounts: [String: Int], unusedFallbackKeys: [String]?, nextBatch: String
        ) {
            self.toDeviceEventsJSON = toDeviceEventsJSON
            self.changedDevices = changedDevices
            self.leftDevices = leftDevices
            self.oneTimeKeyCounts = oneTimeKeyCounts
            self.unusedFallbackKeys = unusedFallbackKeys
            self.nextBatch = nextBatch
        }
    }

    /// Hand a sync response's encryption-relevant parts to the machine, then
    /// drain whatever it wants sent.
    public func receive(_ slice: SyncSlice) async {
        let events = slice.toDeviceEventsJSON
        let changed = slice.changedDevices
        let left = slice.leftDevices
        let otkCounts = slice.oneTimeKeyCounts
        let fallback = slice.unusedFallbackKeys
        let nextBatch = slice.nextBatch

        // The FFI wants the sync's to_device OBJECT — {"events": [...]} — not
        // the bare array. Established empirically against the vendored Rust:
        // an array fails its deserializer, and an empty array succeeding is
        // what kept the wrong shape invisible.
        var normalizedEvents = events.trimmingCharacters(in: .whitespaces)
        if normalizedEvents.hasPrefix("[") {
            normalizedEvents = "{\"events\":\(normalizedEvents)}"
        }

        log("sync: toDevice=\(normalizedEvents.count)b changed=\(changed.count) otk=\(otkCounts)")
        do {
            _ = try machine.receiveSyncChanges(
                events: normalizedEvents,
                deviceChanges: DeviceLists(changed: changed, left: left),
                keyCounts: otkCounts.mapValues { Int32(clamping: $0) },
                unusedFallbackKeys: fallback,
                nextBatchToken: nextBatch,
                decryptionSettings: DecryptionSettings(senderDeviceTrustRequirement: .untrusted)
            )
        } catch {
            log("receiveSyncChanges failed: \(error)")
            // One malformed event must not cost the batch — keys ride in these.
            // Feed events through one at a time, skip the poison, name it.
            salvage(events: normalizedEvents, changed: changed, left: left,
                    otkCounts: otkCounts, fallback: fallback, nextBatch: nextBatch)
        }

        await drainOutgoingRequests()
    }

    private func salvage(
        events: String, changed: [String], left: [String],
        otkCounts: [String: Int], fallback: [String]?, nextBatch: String
    ) {
        // events arrives here in the wrapped shape; pull the array back out.
        guard let data = events.data(using: .utf8),
              let json = try? JSONSerialization.jsonObject(with: data),
              let array = ((json as? [String: Any])?["events"] ?? json) as? [[String: Any]],
              !array.isEmpty else {
            log("salvage impossible: payload held no events")
            return
        }

        var salvaged = 0
        for (index, event) in array.enumerated() {
            let single = Self.encode(["events": [event]])
            do {
                _ = try machine.receiveSyncChanges(
                    events: single,
                    // Device and key state ride once, on the first slice.
                    deviceChanges: DeviceLists(changed: index == 0 ? changed : [],
                                               left: index == 0 ? left : []),
                    keyCounts: index == 0 ? otkCounts.mapValues { Int32(clamping: $0) } : [:],
                    unusedFallbackKeys: index == 0 ? fallback : nil,
                    nextBatchToken: nextBatch,
                    decryptionSettings: DecryptionSettings(senderDeviceTrustRequirement: .untrusted)
                )
                salvaged += 1
            } catch {
                let type = (event["type"] as? String) ?? "?"
                log("POISON event type=\(type): \(error)")
                log("POISON body: \(String(single.prefix(600)))")
            }
        }
        log("salvaged \(salvaged) of \(array.count) to-device events")
    }

    /// Decrypt a room event, returning the plaintext event JSON as a string.
    /// Strings cross actor boundaries; dictionaries of `Any` do not.
    public func decrypt(eventJSON payload: String, roomID: String) async -> String? {
        do {
            let decrypted = try machine.decryptRoomEvent(
                event: payload,
                roomId: roomID,
                handleVerificationEvents: false,
                strictShields: false,
                decryptionSettings: DecryptionSettings(senderDeviceTrustRequirement: .untrusted)
            )
            return decrypted.clearEvent
        } catch {
            log("decrypt failed in \(roomID): \(error)")
            // Usually the room key has not arrived yet; ask for it — once.
            let sessionID = Self.sessionID(ofEventJSON: payload) ?? payload
            if requestedSessions.insert(sessionID).inserted {
                await requestRoomKey(for: payload, roomID: roomID)
            }
            return nil
        }
    }

    /// Ask other devices for a key we are missing, so a message that cannot be
    /// read now may become readable shortly.
    private func requestRoomKey(for event: String, roomID: String) async {
        let pair: KeyRequestPair
        do {
            pair = try machine.requestRoomKey(event: event, roomId: roomID)
        } catch {
            log("requestRoomKey failed: \(error)")
            return
        }
        if let cancellation = pair.cancellation {
            await send(cancellation)
        }
        await send(pair.keyRequest)
    }

    /// The machine's outbound work: key uploads, key queries, to-device sends.
    /// Each must be performed and then marked sent, or it is emitted forever.
    public func drainOutgoingRequests() async {
        do {
            let requests = try machine.outgoingRequests()
            log("outgoing requests: \(requests.count)")
            for request in requests {
                await send(request)
            }
        } catch {
            log("outgoingRequests failed: \(error)")
        }
    }

    private func send(_ request: Request) async {
        do {
            switch request {
            case .toDevice(let requestId, let eventType, let body):
                let path = "/_matrix/client/v3/sendToDevice/\(Self.escape(eventType))/\(Self.escape(requestId))"
                // The FFI serialises only the per-user/device messages map;
                // PUT /sendToDevice requires it wrapped as {"messages": …}.
                // Unwrapped, the server accepts the request but delivers
                // nothing — so every room-key share and key request this device
                // sent silently reached no one, and bridges (which have no
                // access to our key backup) could never read our messages.
                let response = try await perform("PUT", path, "{\"messages\":\(body)}")
                try machine.markRequestAsSent(
                    requestId: requestId, requestType: .toDevice, responseBody: response
                )

            case .keysUpload(let requestId, let body):
                let response = try await perform("POST", "/_matrix/client/v3/keys/upload", body)
                try machine.markRequestAsSent(
                    requestId: requestId, requestType: .keysUpload, responseBody: response
                )

            case .keysQuery(let requestId, let users):
                let payload = ["device_keys": Dictionary(users.map { ($0, [String]()) }, uniquingKeysWith: { a, _ in a })]
                let body = Self.encode(payload)
                let response = try await perform("POST", "/_matrix/client/v3/keys/query", body)
                try machine.markRequestAsSent(
                    requestId: requestId, requestType: .keysQuery, responseBody: response
                )

            case .keysClaim(let requestId, let oneTimeKeys):
                let body = Self.encode(["one_time_keys": oneTimeKeys])
                let response = try await perform("POST", "/_matrix/client/v3/keys/claim", body)
                try machine.markRequestAsSent(
                    requestId: requestId, requestType: .keysClaim, responseBody: response
                )

            case .signatureUpload(let requestId, let body):
                let response = try await perform("POST", "/_matrix/client/v3/keys/signatures/upload", body)
                try machine.markRequestAsSent(
                    requestId: requestId, requestType: .signatureUpload, responseBody: response
                )

            case .keysBackup(let requestId, let version, let rooms):
                let path = "/_matrix/client/v3/room_keys/keys?version=\(Self.escape(version))"
                // The FFI serialises only the inner room map; PUT /room_keys/keys
                // wants it wrapped as {"rooms": …}. Sending it unwrapped is why
                // the server answered with null and nothing was ever backed up.
                let response = try await perform("PUT", path, "{\"rooms\":\(rooms)}")
                try machine.markRequestAsSent(
                    requestId: requestId, requestType: .keysBackup, responseBody: response
                )

            case .roomMessage(let requestId, let roomId, let eventType, let content):
                // The request id doubles as the transaction id, which keeps a
                // retried send idempotent server-side.
                let path = "/_matrix/client/v3/rooms/\(Self.escape(roomId))"
                    + "/send/\(Self.escape(eventType))/\(Self.escape(requestId))"
                let response = try await perform("PUT", path, content)
                try machine.markRequestAsSent(
                    requestId: requestId, requestType: .roomMessage, responseBody: response
                )
            }
            log("sent \(Self.describe(request)) ok")
        } catch {
            // Leaving it unmarked means it is retried on the next drain.
            log("FAILED \(Self.describe(request)): \(error)")
        }
    }

    /// Encrypt an outgoing message for a room, after making sure every device
    /// in it has the current room key.
    public func encrypt(
        roomID: String, eventType: String, contentJSON: String, members: [String]
    ) async throws -> String {
        await trackUsers(members)
        // Establish Olm sessions with anyone we have not talked to yet.
        if let missing = try? machine.getMissingSessions(users: members) {
            await send(missing)
        }

        let settings = EncryptionSettings(
            algorithm: .megolmV1AesSha2,
            rotationPeriod: 604_800,
            rotationPeriodMsgs: 100,
            historyVisibility: .shared,
            onlyAllowTrustedDevices: false,
            errorOnVerifiedUserProblem: false
        )
        let shareRequests = try machine.shareRoomKey(
            roomId: roomID, users: members, settings: settings
        )
        for request in shareRequests {
            await send(request)
        }

        let encrypted = try machine.encrypt(roomId: roomID, eventType: eventType, content: contentJSON)
        // The session just created must reach backup promptly — it is how
        // other devices read this message if direct delivery fails them.
        await uploadPendingBackup()
        return encrypted
    }

    public func identityKeys() -> [String: String] {
        machine.identityKeys()
    }

    /// Turn on backup uploads with the key recovered earlier. Once enabled,
    /// sessions this device creates flow to server-side backup — which other
    /// devices watch, so they can read our messages without any to-device
    /// delivery succeeding.
    /// Turn on backup uploads. When `resetFirst` is set, the machine's
    /// per-session backed-up flags are cleared first — needed once to recover
    /// from the malformed-body era, where uploads were falsely marked sent and
    /// the machine now believes sessions are backed up that the server rejected.
    public func enableBackupUploads(seed: String, version: String, resetFirst: Bool = false) {
        do {
            if resetFirst {
                try? machine.disableBackup()
                log("cleared backup state to re-queue every session")
            }
            let recovery = try BackupRecoveryKey.fromBase64(key: seed)
            try machine.enableBackupV1(key: recovery.megolmV1PublicKey(), version: version)
            let counts = try? machine.roomKeyCounts()
            log("backup uploads enabled for version \(version); "
                + "enabled=\(machine.backupEnabled()) "
                + "total=\(counts?.total ?? -1) backedUp=\(counts?.backedUp ?? -1)")
        } catch {
            log("enableBackup failed: \(error)")
        }
    }

    /// Sign our own device with the imported self-signing key and upload the
    /// signature. A cross-signed device is one other clients trust — Beeper
    /// included — which is what lets our shared keys be accepted.
    public func selfSignDevice() async {
        do {
            let request = try machine.verifyDevice(userId: userID, deviceId: deviceID)
            _ = try await perform("POST", "/_matrix/client/v3/keys/signatures/upload", request.body)
            log("self-signed device \(deviceID) and uploaded the signature")
        } catch {
            log("selfSignDevice failed: \(error)")
        }
    }

    /// Upload sessions not yet in backup — draining the whole queue, not one
    /// batch. A single batch per sync meant a freshly created outbound session
    /// sat behind thousands of restored ones and never reached the server, so
    /// other devices could not read messages sent from here. Bounded so a
    /// runaway cannot spin forever.
    public func uploadPendingBackup() async {
        guard machine.backupEnabled() else {
            log("backup upload skipped: not enabled on the machine")
            return
        }
        var batches = 0
        while batches < 400 {
            do {
                guard let request = try machine.backupRoomKeys() else { break }
                await send(request)
                batches += 1
            } catch {
                log("backupRoomKeys failed: \(error)")
                break
            }
        }
        if batches > 0 {
            let counts = try? machine.roomKeyCounts()
            log("backup drained \(batches) batch(es); now backedUp=\(counts?.backedUp ?? -1)/\(counts?.total ?? -1)")
        }
    }

    /// Tell the machine whose device lists matter. Without this it only ever
    /// tracks its own user, and a room key can only be shared with devices it
    /// knows about — sharing to strangers silently reaches nobody.
    public func trackUsers(_ users: [String]) async {
        do {
            try machine.updateTrackedUsers(users: users)
        } catch {
            log("updateTrackedUsers failed: \(error)")
        }
        // Tracking queues a keys query; run it now so devices are known
        // before the next share.
        await drainOutgoingRequests()
    }

    /// Throw away the current outbound session for a room, forcing the next
    /// send to create and share a fresh one.
    public func discardOutboundSession(roomID: String) {
        do {
            try machine.discardRoomKey(roomId: roomID)
            log("discarded outbound session for \(roomID)")
        } catch {
            log("discardRoomKey failed: \(error)")
        }
    }

    public struct ImportResult: Sendable {
        public var imported: Int
        public var total: Int
    }

    /// Import a room-key export produced by another client.
    ///
    /// A new device is never given historical keys — nobody hands them out
    /// retroactively — so importing an export is how existing conversations
    /// become readable at all. Element and Beeper both export this format
    /// (Settings → Encryption → Export room keys).
    public func importRoomKeys(fileContents: String, passphrase: String) throws -> ImportResult {
        let head = fileContents.prefix(60).replacingOccurrences(of: "\n", with: "\\n")
        log("import attempt: \(fileContents.count) bytes, starts \"\(head)\"")
        do {
            let result = try machine.importRoomKeys(
                keys: fileContents, passphrase: passphrase, progressListener: SilentProgress()
            )
            log("import succeeded: \(result.imported)/\(result.total)")
            return ImportResult(imported: Int(result.imported), total: Int(result.total))
        } catch {
            log("IMPORT FAILED: \(error)")
            throw error
        }
    }

    /// Restore every room key held in server-side backup.
    ///
    /// `backupSeed` is the decrypted m.megolm_backup.v1 secret (a base64
    /// curve25519 seed); `backupJSON` is the body of GET /room_keys/keys.
    /// Each session decrypts individually, so one corrupt entry costs one key,
    /// not the restore.
    public func restoreFromBackup(backupSeed: String, backupJSON: String) throws -> ImportResult {
        let recovery: BackupRecoveryKey
        do {
            recovery = try BackupRecoveryKey.fromBase64(key: backupSeed)
        } catch {
            log("backup seed rejected: \(error)")
            throw error
        }

        guard let data = backupJSON.data(using: .utf8),
              let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let roomsJSON = json["rooms"] as? [String: Any] else {
            log("backup download had no rooms object")
            return ImportResult(imported: 0, total: 0)
        }

        var exported: [[String: Any]] = []
        var total = 0
        for (roomID, roomValue) in roomsJSON {
            guard let sessions = (roomValue as? [String: Any])?["sessions"] as? [String: Any] else {
                continue
            }
            for (sessionID, sessionValue) in sessions {
                total += 1
                guard let sessionData = (sessionValue as? [String: Any])?["session_data"] as? [String: Any],
                      let ephemeral = sessionData["ephemeral"] as? String,
                      let mac = sessionData["mac"] as? String,
                      let ciphertext = sessionData["ciphertext"] as? String else { continue }
                do {
                    let clear = try recovery.decryptV1(
                        ephemeralKey: ephemeral, mac: mac, ciphertext: ciphertext
                    )
                    guard let clearData = clear.data(using: .utf8),
                          var key = (try? JSONSerialization.jsonObject(with: clearData)) as? [String: Any] else {
                        continue
                    }
                    // The backup stores room and session ids in the envelope,
                    // but the import format wants them inside each key.
                    key["room_id"] = roomID
                    key["session_id"] = sessionID
                    exported.append(key)
                } catch {
                    log("backup session \(sessionID) failed to decrypt: \(error)")
                }
            }
        }

        log("backup: decrypted \(exported.count) of \(total) sessions")
        guard !exported.isEmpty else { return ImportResult(imported: 0, total: total) }

        let payload = Self.encode(exported)
        let result = try machine.importDecryptedRoomKeys(
            keys: payload, progressListener: SilentProgress()
        )
        log("backup import: \(result.imported)/\(result.total)")
        return ImportResult(imported: Int(result.imported), total: total)
    }

    /// Decrypt one backed-up session and import it, for filling a single
    /// missing key without replaying the whole backup. Other clients back new
    /// keys up continuously, so this is how a fresh message becomes readable.
    public func importBackupSession(
        roomID: String, sessionID: String,
        ephemeral: String, mac: String, ciphertext: String,
        backupSeed: String
    ) -> Bool {
        do {
            let recovery = try BackupRecoveryKey.fromBase64(key: backupSeed)
            let clear = try recovery.decryptV1(ephemeralKey: ephemeral, mac: mac, ciphertext: ciphertext)
            guard let data = clear.data(using: .utf8),
                  var key = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
                return false
            }
            key["room_id"] = roomID
            key["session_id"] = sessionID
            _ = try machine.importDecryptedRoomKeys(
                keys: Self.encode([key]), progressListener: SilentProgress()
            )
            log("backup fetch imported session \(sessionID)")
            return true
        } catch {
            log("backup fetch failed for \(sessionID): \(error)")
            return false
        }
    }

    /// The backup's public key, for checking a seed against the server's
    /// auth_data before decrypting five thousand sessions with the wrong key.
    public func backupPublicKey(fromSeed seed: String) -> String? {
        (try? BackupRecoveryKey.fromBase64(key: seed))?.megolmV1PublicKey().publicKey
    }

    /// Import cross-signing private keys, which is what makes this device
    /// verified — and verified devices are the ones other clients will share
    /// keys with in future.
    public func importCrossSigning(master: String?, selfSigning: String?, userSigning: String?) async {
        do {
            try machine.importCrossSigningKeys(export: CrossSigningKeyExport(
                masterKey: master, selfSigningKey: selfSigning, userSigningKey: userSigning
            ))
            log("cross-signing keys imported (master=\(master != nil) self=\(selfSigning != nil))")
        } catch {
            log("cross-signing import failed: \(error)")
        }
        // Importing may queue a signature upload; push it out now.
        await drainOutgoingRequests()
    }

    /// How many room keys this device holds — the number that decides whether
    /// anything can be read.
    public func roomKeyCount() -> Int {
        // The machine exposes no count, so a zero-key store is inferred from
        // an export of everything it has.
        guard let export = try? machine.exportRoomKeys(passphrase: "probe", rounds: 1) else {
            return 0
        }
        return export.isEmpty ? 0 : -1
    }

    // MARK: - Helpers

    static func describe(_ request: Request) -> String {
        switch request {
        case .toDevice(_, let eventType, _): return "toDevice(\(eventType))"
        case .keysUpload: return "keysUpload"
        case .keysQuery(_, let users): return "keysQuery(\(users.count) users)"
        case .keysClaim: return "keysClaim"
        case .signatureUpload: return "signatureUpload"
        case .keysBackup: return "keysBackup"
        case .roomMessage(_, _, let eventType, _): return "roomMessage(\(eventType))"
        }
    }

    static func sessionID(ofEventJSON payload: String) -> String? {
        guard let data = payload.data(using: .utf8),
              let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let content = json["content"] as? [String: Any] else { return nil }
        return content["session_id"] as? String
    }

    static func encode(_ value: Any) -> String {
        guard let data = try? JSONSerialization.data(withJSONObject: value),
              let text = String(data: data, encoding: .utf8) else {
            return value is [Any] ? "[]" : "{}"
        }
        return text
    }

    static func escape(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? value
    }

    private func log(_ message: String) {
        CryptoLog.write(message)
    }
}

/// Import progress is not surfaced; the operation is fast enough that a
/// spinner covers it.
private final class SilentProgress: ProgressListener, @unchecked Sendable {
    func onProgress(progress: Int32, total: Int32) {}
}
