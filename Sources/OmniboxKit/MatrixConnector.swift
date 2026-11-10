import Foundation

/// Matrix client speaking the client-server API directly over URLSession:
/// `/login` for a token, `/sync` long-polled for live traffic, `/send` for
/// replies. No SDK, no Rust binary — the API surface Omnibox needs is small.
public actor MatrixConnector: Connector {
    public nonisolated let account: Account

    private let homeserver: URL
    private let accountID: String
    private var accessToken: String?
    /// The device this session logged in as. Room keys are addressed to it, so
    /// it must be stable across launches or every key becomes unusable.
    private var deviceID: String?
    private var crypto: MatrixCrypto?
    private let cryptoStore: URL

    private var context: ConnectorContext?
    private var loop: Task<Void, Never>?
    private var stopped = false

    /// Everything learned about a room from its state events.
    var rooms: [String: RoomState] = [:]
    /// Rooms the account data marks as direct messages.
    private var directRooms: Set<String> = []
    /// roomID -> the other person, from the same m.direct account data. The
    /// definitive answer for what a DM is called, even when membership never
    /// arrived through lazy-loaded sync.
    private var directPartners: [String: String] = [:]
    /// Display names fetched from profiles, for senders whose member events
    /// never carried one — bridge ghosts, mostly.
    private var resolvedProfiles: [String: String] = [:]
    private var profilesFetched: Set<String> = []
    private var unresolvedSenders: Set<String> = []
    /// When each room's name was last looked up, so a room that genuinely has
    /// no name is not re-fetched every sync.
    private var roomNameAttempted: [String: Date] = [:]
    /// When each session was last looked for in backup — retried after a
    /// backoff, because other devices upload keys continuously.
    private var backupFetchAttempted: [String: Date] = [:]

    private let session: URLSession

    struct RoomState {
        var name: String?
        var canonicalAlias: String?
        /// userID -> display name, for rendering senders and naming DMs.
        var members: [String: String] = [:]
        /// userID -> mxc avatar URI, from the same member events.
        var memberAvatars: [String: String] = [:]
        /// Server-computed sample of other members, used to name a room
        /// that has neither a name nor an alias.
        var heroes: [String] = []
        var isEncrypted = false
        var lastEventID: String?
        var title: String?
    }

    public init(account: Account, homeserver: URL, accountID: String) {
        self.account = account
        self.homeserver = homeserver
        self.accountID = accountID
        // A cached token avoids a fresh login on every launch.
        self.accessToken = Keychain.get(Keychain.key(accountID: accountID, purpose: .matrixToken))
        self.deviceID = UserDefaults.standard.string(forKey: "matrix.device.\(accountID)")

        let support = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
        self.cryptoStore = support.appendingPathComponent("Omnibox/crypto/\(accountID)")

        let configuration = URLSessionConfiguration.ephemeral
        // /sync long-polls for 30s; the client timeout must comfortably exceed it.
        configuration.timeoutIntervalForRequest = 90
        configuration.waitsForConnectivity = true
        session = URLSession(configuration: configuration)
    }

    public func start(_ context: ConnectorContext) async {
        self.context = context
        stopped = false
        loop = Task { [weak self] in await self?.runLoop() }
    }

    private func runLoop() async {
        var attempt = 0
        while !stopped && !Task.isCancelled {
            do {
                context?.status(.connecting)
                if accessToken == nil || deviceID == nil { try await login() }
                try startCrypto()
                if let token = accessToken {
                    let host = homeserver.host ?? ""
                    Task { @MainActor in MediaDirectory.shared.setToken(token, forHost: host) }
                }
                context?.status(.live)

                while !stopped && !Task.isCancelled {
                    try await syncOnce()
                    attempt = 0
                }
            } catch {
                guard !stopped else { return }

                // A server asking us to slow down is not a failure.
                if let matrix = error as? MatrixError, let wait = matrix.retryAfter {
                    try? await Task.sleep(for: .milliseconds(wait))
                    continue
                }

                context?.status(.error, Self.describe(error))
                attempt += 1
                // A rejected token is worth retrying once from a clean login.
                if (error as? MatrixError)?.isAuthFailure == true, storedPassword != nil {
                    Keychain.delete(Keychain.key(accountID: accountID, purpose: .matrixToken))
                    accessToken = nil
                }
                let delay = min(60.0, pow(2.0, Double(min(attempt, 6))))
                try? await Task.sleep(for: .seconds(delay))
            }
        }
    }

    // MARK: - Sign-in

    private var storedPassword: String? {
        Keychain.get(Keychain.key(accountID: accountID, purpose: .matrix))
    }

    private func login() async throws {
        guard let password = storedPassword else {
            throw MatrixError("\(account.label) is not signed in — open Accounts and reconnect", status: 0)
        }
        let body: [String: Any] = [
            "type": "m.login.password",
            "identifier": ["type": "m.id.user", "user": account.selfHandle],
            "password": password,
            "initial_device_display_name": "Omnibox",
        ]
        let json = try await request(method: "POST", path: "/_matrix/client/v3/login", body: body)
        guard let token = json["access_token"] as? String else {
            throw MatrixError("login response had no access token", status: 0)
        }
        accessToken = token
        try? Keychain.set(token, for: Keychain.key(accountID: accountID, purpose: .matrixToken))

        // Without the device id the crypto machine cannot be rebuilt on the
        // next launch, and every room key already sent to us becomes orphaned.
        if let device = json["device_id"] as? String {
            deviceID = device
            UserDefaults.standard.set(device, forKey: "matrix.device.\(accountID)")
        }
    }

    /// Bring up the encryption machine and publish this device's keys.
    private func startCrypto() throws {
        guard crypto == nil else { return }
        guard let deviceID else {
            CryptoLog.write("NO DEVICE ID — encryption cannot start")
            return
        }

        // One-time: clear Olm sessions established through the earlier broken
        // to-device path (which delivered nothing, leaving every session
        // one-sided). They re-establish correctly on demand now that shares
        // are delivered — this is what heals conversations already wedged,
        // rather than waiting for a megolm key rotation.
        if context?.cursor("olmreset1") == nil {
            let dbPath = cryptoStore.appendingPathComponent("matrix-sdk-crypto.sqlite3").path
            if FileManager.default.fileExists(atPath: dbPath),
               let db = try? Database(path: dbPath) {
                let cleared = (try? db.run("DELETE FROM session")) ?? 0
                CryptoLog.write("cleared \(cleared) stale Olm sessions for re-establishment")
            }
            context?.setCursor("olmreset1", "1")
        }

        let homeserver = self.homeserver
        let token = accessToken
        let session = self.session

        crypto = try MatrixCrypto(
            userID: account.selfHandle,
            deviceID: deviceID,
            storeDirectory: cryptoStore,
            perform: { method, path, body in
                try await Self.performCryptoRequest(
                    session: session, homeserver: homeserver, token: token,
                    method: method, path: path, body: body
                )
            }
        )

        // With the recovered backup key on hand, our own sessions upload to
        // backup too — the channel other devices already watch.
        if let credentials = loadBackupCredentials(), let crypto {
            let needsSignature = context?.cursor("selfsigned1") == nil
            context?.setCursor("selfsigned1", "1")
            // Once: clear the backup flags left inconsistent by the earlier
            // malformed upload body, so every session re-uploads correctly.
            let resetFirst = context?.cursor("backupbodyfix1") == nil
            context?.setCursor("backupbodyfix1", "1")
            Task {
                await crypto.enableBackupUploads(
                    seed: credentials.seed, version: credentials.version, resetFirst: resetFirst
                )
                if needsSignature {
                    await crypto.selfSignDevice()
                }
                await crypto.uploadPendingBackup()
            }
        } else {
            CryptoLog.write("no backup credentials on hand — run recovery to enable uploads")
        }
    }

    /// The backup seed lives beside the crypto store rather than in the
    /// keychain: an ad-hoc signed bundle gets a fresh identity every rebuild,
    /// which invalidates keychain ACLs and silently loses the item. The store
    /// directory already holds material of the same sensitivity.
    private var backupCredentialsFile: URL {
        cryptoStore.appendingPathComponent("backup-credentials.json")
    }

    private func saveBackupCredentials(seed: String, version: String) {
        context?.setCursor("backup_version", version)
        let payload = ["seed": seed, "version": version]
        if let data = try? JSONSerialization.data(withJSONObject: payload) {
            try? data.write(to: backupCredentialsFile, options: .atomic)
            try? FileManager.default.setAttributes(
                [.posixPermissions: 0o600], ofItemAtPath: backupCredentialsFile.path
            )
        }
        try? Keychain.set(seed, for: Keychain.key(accountID: accountID, purpose: .backupKey))
    }

    private func loadBackupCredentials() -> (seed: String, version: String)? {
        if let data = try? Data(contentsOf: backupCredentialsFile),
           let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: String],
           let seed = json["seed"], let version = json["version"] {
            return (seed, version)
        }
        // Legacy location; migrate it forward when readable.
        if let seed = Keychain.get(Keychain.key(accountID: accountID, purpose: .backupKey)),
           let version = context?.cursor("backup_version") {
            saveBackupCredentials(seed: seed, version: version)
            return (seed, version)
        }
        return nil
    }

    /// The crypto machine speaks in raw JSON strings, so its transport stays
    /// separate from the typed request path the rest of the connector uses.
    private static func performCryptoRequest(
        session: URLSession, homeserver: URL, token: String?,
        method: String, path: String, body: String
    ) async throws -> String {
        let pieces = path.components(separatedBy: "?")
        var query: [String: String] = [:]
        if pieces.count > 1 {
            for pair in pieces[1].components(separatedBy: "&") {
                let kv = pair.components(separatedBy: "=")
                if kv.count == 2 { query[kv[0]] = kv[1].removingPercentEncoding ?? kv[1] }
            }
        }
        guard let url = buildURL(homeserver: homeserver, encodedPath: pieces[0], query: query) else {
            throw MatrixError("could not build a crypto request URL", status: 0)
        }

        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if let token { request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        request.httpBody = Data(body.utf8)

        let (data, response) = try await session.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
            throw MatrixError((json["error"] as? String) ?? "HTTP \(status)", status: status)
        }
        return String(decoding: data, as: UTF8.self)
    }

    // MARK: - Sync

    private func syncOnce() async throws {
        var query = ["timeout": "30000"]
        if let since = context?.cursor("since"), !since.isEmpty {
            query["since"] = since
        } else {
            query["filter"] = Self.initialSyncFilter
        }

        let json = try await request(method: "GET", path: "/_matrix/client/v3/sync", query: query)
        if let next = json["next_batch"] as? String {
            context?.setCursor("since", next)
        }
        absorbAccountData(json)

        // To-device traffic carries the room keys, so it must be consumed
        // before the timeline that needs them.
        if let crypto {
            let deviceLists = json["device_lists"] as? [String: Any] ?? [:]
            let toDevice = ((json["to_device"] as? [String: Any])?["events"] as? [[String: Any]]) ?? []
            await crypto.receive(MatrixCrypto.SyncSlice(
                toDeviceEventsJSON: MatrixCrypto.encode(toDevice),
                changedDevices: (deviceLists["changed"] as? [String]) ?? [],
                leftDevices: (deviceLists["left"] as? [String]) ?? [],
                oneTimeKeyCounts: (json["device_one_time_keys_count"] as? [String: Int]) ?? [:],
                unusedFallbackKeys: json["device_unused_fallback_key_types"] as? [String],
                nextBatch: (json["next_batch"] as? String) ?? ""
            ))

            // Room keys ride in on to-device traffic; when some arrives, the
            // messages waiting on it are worth another attempt.
            let toDeviceCount = ((json["to_device"] as? [String: Any])?["events"] as? [[String: Any]])?.count ?? 0
            if toDeviceCount > 0 {
                await retryPendingDecryption()
            }
        }
        await process(sync: json)
        await resolveSenderNames()
        await resolveRoomNames()
    }

    /// Backfill names for rooms whose title never resolved — synced before
    /// their m.room.name state arrived, which incremental syncs never re-send.
    /// Fetches the name state, falling back to the joined-member list.
    private func resolveRoomNames() async {
        guard let store = context?.store,
              let rooms = try? store.conversationsNeedingTitle(accountID: accountID) else { return }

        var attempted = 0
        for (roomID, currentTitle) in rooms {
            if attempted >= 12 { break }
            if let last = roomNameAttempted[roomID], Date().timeIntervalSince(last) < 600 { continue }
            roomNameAttempted[roomID] = Date()
            attempted += 1

            // An explicit room name is authoritative — apply it whenever it
            // differs, which is what corrects a room stuck on a member list.
            if let nameState = try? await request(
                method: "GET",
                path: "/_matrix/client/v3/rooms/\(Self.escape(roomID))/state/m.room.name"
            ), let name = nameState["name"] as? String, !name.isEmpty {
                if name != currentTitle {
                    self.rooms[roomID, default: RoomState()].name = name
                    try? store.renameConversation(accountID: accountID, externalID: roomID, title: name)
                }
                continue
            }

            // No explicit name. Only build a member title when the current one
            // is genuinely unresolved — never overwrite an existing member list
            // with a freshly computed one, which would just churn.
            let unresolved = currentTitle.isEmpty || currentTitle == roomID
                || currentTitle.hasPrefix("!")
            guard unresolved else { continue }
            _ = await fetchJoinedMembers(roomID)
            let state = self.rooms[roomID] ?? RoomState()
            if let title = title(for: roomID, state: state), title != roomID, !title.isEmpty {
                try? store.renameConversation(accountID: accountID, externalID: roomID, title: title)
            }
        }
    }

    /// Fetch profile display names for senders we could not name from room
    /// state. Applies them three ways: to the cache for future messages, to
    /// rows already stored, and to room titles built from member lists.
    private func resolveSenderNames() async {
        let batch = Array(unresolvedSenders.prefix(30))
        guard !batch.isEmpty else { return }

        var changed = false
        for user in batch {
            unresolvedSenders.remove(user)

            let profile: [String: Any]
            do {
                profile = try await request(
                    method: "GET",
                    path: "/_matrix/client/v3/profile/\(Self.escape(user))"
                )
            } catch let error as MatrixError where error.status == 404 {
                // No profile is a definitive answer; do not ask again.
                profilesFetched.insert(user)
                continue
            } catch {
                // A transient failure is not — leave the user queued for retry.
                unresolvedSenders.insert(user)
                continue
            }
            profilesFetched.insert(user)

            if let avatar = profile["avatar_url"] as? String {
                registerAvatar(handle: user, mxc: avatar)
            }
            guard let name = profile["displayname"] as? String, !name.isEmpty else { continue }

            resolvedProfiles[user] = name
            try? context?.store.updateSenderName(accountID: accountID, handle: user, name: name)
            changed = true

            // Rooms named after their members pick the new name up too.
            for (roomID, var state) in rooms
            where state.members[user] != nil || state.heroes.contains(user)
                || directPartners[roomID] == user {
                state.members[user] = name
                let previous = state.title
                state.title = title(for: roomID, state: state)
                rooms[roomID] = state
                if let updated = state.title, updated != previous {
                    context?.rename(threadKey: roomID, title: updated)
                }
            }
        }
        if changed {
            context?.poke()
        }
    }

    /// Ask for a slice of recent timeline and only the state that affects how
    /// a room is displayed, rather than its entire history of membership.
    static let initialSyncFilter = """
    {"room":{"timeline":{"limit":40},"state":{"lazy_load_members":true}}}
    """

    /// `m.direct` is what makes a room a DM; it lives in account data, not state.
    func absorbAccountData(_ json: [String: Any]) {
        guard let events = (json["account_data"] as? [String: Any])?["events"] as? [[String: Any]] else {
            return
        }
        for event in events where (event["type"] as? String) == "m.direct" {
            guard let content = event["content"] as? [String: Any] else { continue }
            directRooms.removeAll()
            directPartners.removeAll()
            for (userID, value) in content {
                for roomID in (value as? [String] ?? []) {
                    directRooms.insert(roomID)
                    directPartners[roomID] = userID
                }
            }
        }
    }

    /// Test seam: lets a sync payload be fed in without a network round trip.
    /// Sync parsing is the core of this connector and is worth exercising
    /// directly rather than only through a live server.
    func inject(context: ConnectorContext) {
        self.context = context
    }

    func process(sync json: [String: Any]) async {
        guard let allRooms = json["rooms"] as? [String: Any] else { return }

        for (roomID, value) in (allRooms["join"] as? [String: Any]) ?? [:] {
            guard let room = value as? [String: Any] else { continue }
            await processJoined(roomID: roomID, room: room)
        }

        // A room we left should stop occupying the inbox.
        for (roomID, _) in (allRooms["leave"] as? [String: Any]) ?? [:] {
            rooms.removeValue(forKey: roomID)
        }
    }

    private func processJoined(roomID: String, room: [String: Any]) async {
        var state = rooms[roomID] ?? RoomState()

        if let summary = room["summary"] as? [String: Any],
           let heroes = summary["m.heroes"] as? [String] {
            state.heroes = heroes
        }

        // State first, so a rename applies to this batch's own messages.
        let stateEvents = ((room["state"] as? [String: Any])?["events"] as? [[String: Any]]) ?? []
        let timeline = (room["timeline"] as? [String: Any]) ?? [:]
        let timelineEvents = (timeline["events"] as? [[String: Any]]) ?? []

        for event in stateEvents + timelineEvents {
            absorb(event, into: &state, roomID: roomID)
        }

        let previousTitle = state.title
        state.title = title(for: roomID, state: state)
        rooms[roomID] = state

        if let title = state.title, title != previousTitle, previousTitle != nil {
            context?.rename(threadKey: roomID, title: title)
        }

        for event in timelineEvents {
            await handle(event, roomID: roomID, state: state)
        }
    }

    /// Fold a state event into what we know about a room.
    private func absorb(_ event: [String: Any], into state: inout RoomState, roomID: String) {
        guard let type = event["type"] as? String else { return }
        let content = event["content"] as? [String: Any] ?? [:]

        switch type {
        case "m.room.name":
            let name = content["name"] as? String
            state.name = (name?.isEmpty ?? true) ? nil : name
        case "m.room.canonical_alias":
            state.canonicalAlias = content["alias"] as? String
        case "m.room.encryption":
            state.isEncrypted = true
            // Room state only arrives on an initial sync; a relaunch resumes
            // incrementally and would forget this. Persist it.
            context?.setCursor("enc.\(roomID)", "1")
        case "m.room.avatar":
            if let avatar = content["url"] as? String {
                // The header's avatar keys off the room id.
                registerAvatar(handle: roomID, mxc: avatar)
            }
        case "m.room.member":
            guard let userID = event["state_key"] as? String else { return }
            if (content["membership"] as? String) == "join" {
                state.members[userID] = (content["displayname"] as? String) ?? Self.localpart(userID)
                if let avatar = content["avatar_url"] as? String {
                    state.memberAvatars[userID] = avatar
                    registerAvatar(handle: userID, mxc: avatar)
                }
            } else {
                state.members.removeValue(forKey: userID)
            }
        default:
            break
        }
    }

    // MARK: - Events

    private func handle(_ event: [String: Any], roomID: String, state: RoomState) async {
        guard let type = event["type"] as? String else { return }

        switch type {
        case "m.room.redaction":
            // Both the modern `redacts` field and the legacy top-level one.
            let target = (event["redacts"] as? String)
                ?? ((event["content"] as? [String: Any])?["redacts"] as? String)
            if let target { context?.redact(externalID: target) }

        case "m.room.encrypted":
            await handleEncrypted(event, roomID: roomID, state: state)

        case "m.room.message":
            handleMessage(event, roomID: roomID, state: state)

        default:
            break
        }
    }

    /// Decrypt an encrypted event and treat the plaintext as an ordinary one.
    /// A message that cannot be read yet still appears, so the room does not
    /// look empty while its key is in flight.
    private func handleEncrypted(_ event: [String: Any], roomID: String, state: RoomState) async {
        guard let crypto else {
            if let placeholder = encryptedPlaceholder(event, roomID: roomID, state: state) {
                context?.deliver(placeholder)
            }
            return
        }

        let payload = MatrixCrypto.encode(event)
        var clear = await crypto.decrypt(eventJSON: payload, roomID: roomID)

        // The key may simply not have reached this device — but other clients
        // back keys up continuously, so ask the backup for this one session.
        if clear == nil, let filled = await fetchSessionFromBackup(event: event, roomID: roomID) {
            clear = filled ? await crypto.decrypt(eventJSON: payload, roomID: roomID) : nil
        }

        guard let clear,
              let data = clear.data(using: .utf8),
              var decrypted = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
            if let placeholder = encryptedPlaceholder(event, roomID: roomID, state: state) {
                context?.deliver(placeholder)
                // Keep the ciphertext: the sync cursor moves past this event,
                // so without it the message stays locked even once keys land.
                if let eventID = event["event_id"] as? String {
                    try? context?.store.rememberUndecrypted(
                        accountID: accountID, externalID: eventID,
                        roomID: roomID, eventJSON: payload
                    )
                }
            }
            return
        }

        // The plaintext carries type and content but not the envelope, so the
        // identity of the original event has to be carried across.
        decrypted["event_id"] = event["event_id"]
        decrypted["sender"] = event["sender"]
        decrypted["origin_server_ts"] = event["origin_server_ts"]

        if (decrypted["type"] as? String) == "m.room.message" {
            handleMessage(decrypted, roomID: roomID, state: state)
        }
    }

    private func handleMessage(_ event: [String: Any], roomID: String, state: RoomState) {
        guard let content = event["content"] as? [String: Any] else { return }

        // An edit replaces an earlier event rather than adding a new one.
        if let relation = content["m.relates_to"] as? [String: Any],
           (relation["rel_type"] as? String) == "m.replace",
           let target = relation["event_id"] as? String {
            let replacement = (content["m.new_content"] as? [String: Any]) ?? [:]
            if let body = replacement["body"] as? String {
                context?.amend(externalID: target, body: Self.render(msgtype: replacement["msgtype"] as? String,
                                                                     body: body,
                                                                     sender: event["sender"] as? String,
                                                                     state: state))
            }
            return
        }

        if let message = convert(event, roomID: roomID, state: state) {
            rooms[roomID]?.lastEventID = message.externalID
            context?.deliver(message)
        }
    }

    private func convert(_ event: [String: Any], roomID: String, state: RoomState) -> IncomingMessage? {
        guard let eventID = event["event_id"] as? String,
              let sender = event["sender"] as? String,
              let content = event["content"] as? [String: Any] else { return nil }

        // A redacted event keeps its id but loses its content.
        if let unsigned = event["unsigned"] as? [String: Any], unsigned["redacted_because"] != nil {
            return nil
        }

        guard var body = content["body"] as? String, !body.isEmpty else { return nil }
        let msgtype = content["msgtype"] as? String

        // Replies carry the quoted original in the body; strip that fallback.
        if let relation = content["m.relates_to"] as? [String: Any],
           relation["m.in_reply_to"] != nil {
            body = Self.stripReplyFallback(body)
        }

        var attachments: [Attachment] = []
        if let msgtype, msgtype != "m.text", msgtype != "m.notice", msgtype != "m.emote" {
            let info = content["info"] as? [String: Any] ?? [:]
            let mime = info["mimetype"] as? String ?? "application/octet-stream"
            let size = info["size"] as? Int ?? 0

            // Encrypted rooms wrap media in a `file` object carrying the mxc and
            // the AES key/IV; plaintext rooms put the mxc directly in `url`.
            if let file = content["file"] as? [String: Any],
               let mxc = file["url"] as? String,
               let jwk = file["key"] as? [String: Any],
               let k = jwk["k"] as? String,
               let iv = file["iv"] as? String {
                attachments.append(Attachment(
                    filename: body, mimeType: mime, size: size,
                    url: Self.downloadURL(for: mxc, homeserver: homeserver)?.absoluteString,
                    key: k, iv: iv
                ))
            } else if let mxc = content["url"] as? String {
                attachments.append(Attachment(
                    filename: body, mimeType: mime, size: size,
                    url: Self.downloadURL(for: mxc, homeserver: homeserver)?.absoluteString
                ))
            }
        }

        let knownName = state.members[sender] ?? resolvedProfiles[sender]
        if knownName == nil, !profilesFetched.contains(sender) {
            unresolvedSenders.insert(sender)
        }
        return IncomingMessage(
            externalID: eventID,
            threadKey: roomID,
            threadTitle: state.title ?? title(for: roomID, state: state) ?? roomID,
            participants: state.members.keys.sorted(),
            senderName: knownName ?? Self.localpart(sender),
            senderHandle: sender,
            sentAt: Self.timestamp(event),
            subject: nil,
            body: Self.render(msgtype: msgtype, body: body, sender: sender, state: state),
            outbound: sender == account.selfHandle,
            read: false,
            attachments: attachments
        )
    }

    private func encryptedPlaceholder(
        _ event: [String: Any], roomID: String, state: RoomState
    ) -> IncomingMessage? {
        guard let eventID = event["event_id"] as? String,
              let sender = event["sender"] as? String else { return nil }

        return IncomingMessage(
            externalID: eventID,
            threadKey: roomID,
            threadTitle: state.title ?? roomID,
            participants: state.members.keys.sorted(),
            senderName: state.members[sender] ?? Self.localpart(sender),
            senderHandle: sender,
            sentAt: Self.timestamp(event),
            subject: nil,
            body: "🔒 Encrypted message — Omnibox cannot decrypt this yet.",
            outbound: sender == account.selfHandle,
            read: false
        )
    }

    /// An emote reads as an action rather than speech.
    static func render(msgtype: String?, body: String, sender: String?, state: RoomState?) -> String {
        guard msgtype == "m.emote" else { return body }
        let name = sender.flatMap { state?.members[$0] } ?? sender.map(localpart) ?? "someone"
        return "* \(name) \(body)"
    }

    static func timestamp(_ event: [String: Any]) -> Date {
        guard let millis = event["origin_server_ts"] as? Double else { return Date() }
        return Date(timeIntervalSince1970: millis / 1000)
    }

    /// The legacy reply fallback prefixes the body with the quoted original as
    /// "> " lines followed by a blank line. Those are chrome, not content.
    static func stripReplyFallback(_ body: String) -> String {
        var lines = body.components(separatedBy: "\n")
        var quoted = 0
        while quoted < lines.count, lines[quoted].hasPrefix(">") { quoted += 1 }
        guard quoted > 0 else { return body }

        lines.removeFirst(quoted)
        while let first = lines.first, first.trimmingCharacters(in: .whitespaces).isEmpty {
            lines.removeFirst()
        }
        let stripped = lines.joined(separator: "\n")
        // If it was quotes all the way down, the original is better than nothing.
        return stripped.isEmpty ? body : stripped
    }

    /// Hand an avatar to the shared directory as an authenticated thumbnail.
    private func registerAvatar(handle: String, mxc: String) {
        guard let url = Self.thumbnailURL(for: mxc, homeserver: homeserver) else { return }
        let bearer = accessToken
        Task { @MainActor in
            AvatarDirectory.shared.register(handle: handle, url: url, bearer: bearer)
        }
    }

    /// mxc://server/id → a small authenticated thumbnail, which is what an
    /// avatar wants — full downloads waste a photo-sized fetch per sender.
    static func thumbnailURL(for mxc: String, homeserver: URL) -> URL? {
        guard mxc.hasPrefix("mxc://") else { return nil }
        let path = String(mxc.dropFirst("mxc://".count))
        let parts = path.split(separator: "/", maxSplits: 1)
        guard parts.count == 2 else { return nil }
        return buildURL(
            homeserver: homeserver,
            encodedPath: "/_matrix/client/v1/media/thumbnail/\(segment(parts[0]))/\(segment(parts[1]))",
            query: ["width": "96", "height": "96", "method": "crop"]
        )
    }

    /// mxc://server/id → the authenticated media download endpoint.
    static func downloadURL(for mxc: String, homeserver: URL) -> URL? {
        guard mxc.hasPrefix("mxc://") else { return nil }
        let path = String(mxc.dropFirst("mxc://".count))
        let parts = path.split(separator: "/", maxSplits: 1)
        guard parts.count == 2 else { return nil }
        return homeserver.appendingPathComponent(
            "_matrix/client/v1/media/download/\(parts[0])/\(parts[1])"
        )
    }

    // MARK: - Naming

    /// Room naming, in the precedence the spec lays out: an explicit name, then
    /// the canonical alias, then who is in it, then the bare id. Anyone the
    /// title needs but cannot name yet is queued for a profile lookup, so the
    /// title corrects itself on a later pass.
    private func title(for roomID: String, state: RoomState) -> String? {
        if let name = state.name, !name.isEmpty { return name }
        if let alias = state.canonicalAlias, !alias.isEmpty { return alias }

        var others = (state.heroes.isEmpty
                      ? state.members.keys.filter { $0 != account.selfHandle }
                      : state.heroes.filter { $0 != account.selfHandle })
            .sorted()
        if others.isEmpty, let partner = directPartners[roomID] {
            others = [partner]
        }
        guard !others.isEmpty else {
            // A room with nobody else in it is one everyone has left.
            return directRooms.contains(roomID) ? "Empty conversation" : roomID
        }

        // Member events name people; profiles fill in whoever they missed.
        let names = state.members.merging(resolvedProfiles) { member, _ in member }
        for user in others where names[user] == nil && !profilesFetched.contains(user) {
            unresolvedSenders.insert(user)
        }
        return Self.describeMembers(others, names: names)
    }

    static func describeMembers(_ userIDs: [String], names: [String: String]) -> String {
        let display = userIDs.map { names[$0] ?? localpart($0) }
        switch display.count {
        case 1: return display[0]
        case 2: return "\(display[0]) and \(display[1])"
        case 3: return "\(display[0]), \(display[1]) and \(display[2])"
        default: return "\(display[0]), \(display[1]) and \(display.count - 2) others"
        }
    }

    static func localpart(_ userID: String) -> String {
        guard userID.hasPrefix("@"), let colon = userID.firstIndex(of: ":") else { return userID }
        return String(userID[userID.index(after: userID.startIndex)..<colon])
    }

    /// Kept for callers that only have ids to work with.
    static func fallbackTitle(roomID: String, members: [String], me: String) -> String {
        let others = members.filter { $0 != me }
        guard !others.isEmpty else { return roomID }
        return describeMembers(others, names: [:])
    }

    // MARK: - Sending

    public func send(to conversation: Conversation, body: String) async throws {
        // A transaction id makes a retried send idempotent server-side.
        let transactionID = "omnibox-\(UUID().uuidString)"
        let roomID = conversation.externalID
        let content: [String: Any] = ["msgtype": "m.text", "body": body]

        // In an encrypted room a plaintext send would be rejected, and worse,
        // would leak the message to the server.
        if let crypto, await isRoomEncrypted(roomID) {
            var members = rooms[roomID]?.members.keys.sorted() ?? []
            if members.isEmpty {
                members = await fetchJoinedMembers(roomID)
            }
            guard !members.isEmpty else {
                throw MatrixError("could not load this room's members to encrypt for", status: 0)
            }
            // One-time repair: sessions shared before the URL-encoding fix
            // went out under a mangled event type, so recipients never
            // received them while the machine believes they did. Rotate.
            if context?.cursor("sharefix1.\(roomID)") == nil {
                await crypto.discardOutboundSession(roomID: roomID)
                context?.setCursor("sharefix1.\(roomID)", "1")
            }
            let encrypted = try await crypto.encrypt(
                roomID: roomID, eventType: "m.room.message",
                contentJSON: MatrixCrypto.encode(content), members: members
            )
            guard let data = encrypted.data(using: .utf8),
                  let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
                throw MatrixError("could not encrypt the message", status: 0)
            }
            let path = "/_matrix/client/v3/rooms/\(Self.escape(roomID))"
                + "/send/m.room.encrypted/\(transactionID)"
            _ = try await request(method: "PUT", path: path, body: json)
            return
        }

        let path = "/_matrix/client/v3/rooms/\(Self.escape(roomID))"
            + "/send/m.room.message/\(transactionID)"
        _ = try await request(method: "PUT", path: path, body: content)
        // The echo arrives on the next /sync, so nothing is inserted locally.
    }

    public func markRead(_ conversation: Conversation) async {
        guard let eventID = rooms[conversation.externalID]?.lastEventID else { return }
        let path = "/_matrix/client/v3/rooms/\(Self.escape(conversation.externalID))"
            + "/receipt/m.read/\(Self.escape(eventID))"
        // Read receipts are best effort; a failure must never block the UI.
        _ = try? await request(method: "POST", path: path, body: [:])
    }

    /// Import a room-key export from another client, then retry anything that
    /// is still sitting locked.
    public func importRoomKeys(fileContents: String, passphrase: String) async throws -> (Int, Int) {
        guard let crypto else {
            throw MatrixError("encryption is not running for this account", status: 0)
        }
        let result = try await crypto.importRoomKeys(
            fileContents: fileContents, passphrase: passphrase
        )
        CryptoLog.write("imported \(result.imported)/\(result.total) room keys")
        await unlockOrResync()
        return (result.imported, result.total)
    }

    /// Restore everything from the homeserver using the account's recovery
    /// code: unlock secret storage, pull the megolm backup key and the
    /// cross-signing keys out of it, download the key backup, and import it.
    /// One paste instead of an export file.
    public func restoreFromRecovery(_ input: String) async throws -> (Int, Int) {
        guard let crypto else {
            throw MatrixError("encryption is not running for this account", status: 0)
        }

        // 1. Which secret-storage key does this account use?
        guard let defaultKey = try await accountData("m.secret_storage.default_key"),
              let keyID = defaultKey["key"] as? String else {
            throw MatrixError(
                "this account has no secret storage — there is no backup to restore from",
                status: 0
            )
        }
        guard let keyInfo = try await accountData("m.secret_storage.key.\(keyID)") else {
            throw MatrixError("the secret storage key description is missing", status: 0)
        }
        CryptoLog.write("secret storage key id \(keyID)")

        // 2. Turn what the user typed into the storage key.
        let storageKey: Data
        do {
            storageKey = try SecretStorage.decodeRecoveryKey(input)
        } catch {
            if let passphrase = keyInfo["passphrase"] as? [String: Any],
               let salt = passphrase["salt"] as? String {
                let iterations = (passphrase["iterations"] as? Int) ?? 500_000
                storageKey = SecretStorage.keyFromPassphrase(input, salt: salt, iterations: iterations)
                CryptoLog.write("derived storage key from passphrase")
            } else {
                throw error
            }
        }

        // 3. Check it before touching anything real.
        if let iv = keyInfo["iv"] as? String, let mac = keyInfo["mac"] as? String {
            guard SecretStorage.verifyKey(storageKey, iv: iv, mac: mac) else {
                throw MatrixError(
                    "that recovery key does not match this account's secret storage",
                    status: 0
                )
            }
            CryptoLog.write("recovery key verified against key-check")
        }

        // 4. The backup key itself.
        guard let backupSecret = try await accountData("m.megolm_backup.v1") else {
            throw MatrixError("this account has no megolm key backup secret", status: 0)
        }
        let backupSeed = try decryptSecret(
            backupSecret, name: "m.megolm_backup.v1", keyID: keyID, storageKey: storageKey
        )

        // 5. Cross-signing keys make this device verified, which is what lets
        //    other clients share future keys with it. Best effort.
        async let master = decryptOptionalSecret(
            "m.cross_signing.master", keyID: keyID, storageKey: storageKey
        )
        async let selfSigning = decryptOptionalSecret(
            "m.cross_signing.self_signing", keyID: keyID, storageKey: storageKey
        )
        async let userSigning = decryptOptionalSecret(
            "m.cross_signing.user_signing", keyID: keyID, storageKey: storageKey
        )
        await crypto.importCrossSigning(
            master: await master, selfSigning: await selfSigning, userSigning: await userSigning
        )

        // 6. Sanity-check the seed against the server's backup version.
        let version = try await request(method: "GET", path: "/_matrix/client/v3/room_keys/version")
        guard let versionID = version["version"] as? String else {
            throw MatrixError("the server reports no key backup", status: 0)
        }
        if let auth = version["auth_data"] as? [String: Any],
           let serverKey = auth["public_key"] as? String,
           let ourKey = await crypto.backupPublicKey(fromSeed: backupSeed),
           serverKey != ourKey {
            throw MatrixError(
                "the recovered backup key does not match the server's backup — "
                + "the backup may have been reset since this recovery code was issued",
                status: 0
            )
        }
        CryptoLog.write("restoring backup version \(versionID)")
        // Keep the proven seed: new messages whose keys arrive in backup later
        // can then be filled in one session at a time.
        saveBackupCredentials(seed: backupSeed, version: versionID)

        // 7. Download and import everything.
        let backup = try await request(
            method: "GET", path: "/_matrix/client/v3/room_keys/keys",
            query: ["version": versionID]
        )
        let result = try await crypto.restoreFromBackup(
            backupSeed: backupSeed, backupJSON: MatrixCrypto.encode(backup)
        )

        // Wire the live session up immediately — uploads and the device
        // signature should not wait for a relaunch.
        await crypto.enableBackupUploads(seed: backupSeed, version: versionID, resetFirst: true)
        context?.setCursor("backupbodyfix1", "1")
        if context?.cursor("selfsigned1") == nil {
            context?.setCursor("selfsigned1", "1")
            await crypto.selfSignDevice()
        }
        await crypto.uploadPendingBackup()

        await unlockOrResync()
        return (result.imported, result.total)
    }

    /// Is this room encrypted? Memory first, then the flag persisted from an
    /// earlier sync, then the server itself — never assume plaintext just
    /// because state has not arrived this session.
    private func isRoomEncrypted(_ roomID: String) async -> Bool {
        if rooms[roomID]?.isEncrypted == true { return true }
        if let stored = context?.cursor("enc.\(roomID)") { return stored == "1" }

        let encrypted: Bool
        do {
            _ = try await request(
                method: "GET",
                path: "/_matrix/client/v3/rooms/\(Self.escape(roomID))/state/m.room.encryption"
            )
            encrypted = true
        } catch let error as MatrixError where error.status == 404 {
            encrypted = false
        } catch {
            // Unknown is not permission to leak plaintext into an encrypted
            // room; treat a failed check as encrypted.
            return true
        }
        context?.setCursor("enc.\(roomID)", encrypted ? "1" : "0")
        if encrypted {
            rooms[roomID, default: RoomState()].isEncrypted = true
        }
        return encrypted
    }

    /// Fetch a room's membership when sync never delivered it — required to
    /// know which devices an outgoing room key must reach. The response also
    /// carries names and avatars, so those are absorbed while we are here.
    private func fetchJoinedMembers(_ roomID: String) async -> [String] {
        guard let response = try? await request(
            method: "GET",
            path: "/_matrix/client/v3/rooms/\(Self.escape(roomID))/joined_members"
        ), let joined = response["joined"] as? [String: Any] else { return [] }

        var state = rooms[roomID] ?? RoomState()
        for (userID, value) in joined {
            let profile = value as? [String: Any]
            state.members[userID] = (profile?["display_name"] as? String) ?? Self.localpart(userID)
            if let avatar = profile?["avatar_url"] as? String {
                registerAvatar(handle: userID, mxc: avatar)
            }
        }
        rooms[roomID] = state
        return state.members.keys.sorted()
    }

    /// Pull one missing megolm session out of server-side key backup.
    /// Returns nil when the attempt is not worth making, false when it failed,
    /// true when a key was imported and a retry is worthwhile.
    private func fetchSessionFromBackup(event: [String: Any], roomID: String) async -> Bool? {
        guard let crypto,
              let content = event["content"] as? [String: Any],
              let sessionID = content["session_id"] as? String,
              let credentials = loadBackupCredentials() else { return nil }
        let seed = credentials.seed
        let version = credentials.version
        if let last = backupFetchAttempted[sessionID], Date().timeIntervalSince(last) < 90 {
            return nil
        }
        backupFetchAttempted[sessionID] = Date()

        guard let response = try? await request(
            method: "GET",
            path: "/_matrix/client/v3/room_keys/keys/\(Self.escape(roomID))/\(Self.escape(sessionID))",
            query: ["version": version]
        ), let sessionData = response["session_data"] as? [String: Any],
           let ephemeral = sessionData["ephemeral"] as? String,
           let mac = sessionData["mac"] as? String,
           let ciphertext = sessionData["ciphertext"] as? String else {
            CryptoLog.write("session \(sessionID) not in backup yet")
            return false
        }

        return await crypto.importBackupSession(
            roomID: roomID, sessionID: sessionID,
            ephemeral: ephemeral, mac: mac, ciphertext: ciphertext, backupSeed: seed
        )
    }

    /// GET one account-data blob, nil when it does not exist.
    private func accountData(_ type: String) async throws -> [String: Any]? {
        do {
            return try await request(
                method: "GET",
                path: "/_matrix/client/v3/user/\(Self.escape(account.selfHandle))/account_data/\(Self.escape(type))"
            )
        } catch let error as MatrixError where error.status == 404 {
            return nil
        }
    }

    /// Pull the encrypted blob for our key id out of a secret and decrypt it.
    /// SSSS stores secret values as strings, so the plaintext is returned as one.
    private func decryptSecret(
        _ json: [String: Any], name: String, keyID: String, storageKey: Data
    ) throws -> String {
        guard let encrypted = json["encrypted"] as? [String: Any],
              let forOurKey = encrypted[keyID] as? [String: Any],
              let secret = SecretStorage.EncryptedSecret(json: forOurKey) else {
            throw MatrixError("the secret \(name) is not encrypted with key \(keyID)", status: 0)
        }
        let plaintext = try SecretStorage.decryptSecret(secret, name: name, storageKey: storageKey)
        return String(decoding: plaintext, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private func decryptOptionalSecret(
        _ name: String, keyID: String, storageKey: Data
    ) async -> String? {
        guard let json = ((try? await accountData(name)) ?? nil) else { return nil }
        return try? decryptSecret(json, name: name, keyID: keyID, storageKey: storageKey)
    }

    /// After keys arrive by any route: retry what was kept, and if nothing was
    /// retryable (messages stored before ciphertext was kept), re-fetch.
    private func unlockOrResync() async {
        let unlocked = await retryPendingDecryption()
        CryptoLog.write("unlocked \(unlocked) previously locked messages")
        if unlocked == 0, let context {
            CryptoLog.write("no retryable events; re-syncing this account from scratch")
            try? context.store.deleteMessages(accountID: accountID)
            context.setCursor("since", "")
            rooms.removeAll()
        }
    }

    /// Walk everything that could not be decrypted before and try again.
    /// Called after a key import, and after any sync that brought room keys.
    @discardableResult
    public func retryPendingDecryption() async -> Int {
        guard let crypto, let context else { return 0 }
        guard let pending = try? context.store.pendingDecryption(accountID: accountID),
              !pending.isEmpty else { return 0 }

        CryptoLog.write("retrying \(pending.count) locked messages")
        var unlocked = 0

        for item in pending {
            var attempt = await crypto.decrypt(eventJSON: item.eventJSON, roomID: item.roomID)
            if attempt == nil,
               let data = item.eventJSON.data(using: .utf8),
               let event = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
               let filled = await fetchSessionFromBackup(event: event, roomID: item.roomID), filled {
                attempt = await crypto.decrypt(eventJSON: item.eventJSON, roomID: item.roomID)
            }
            guard let clear = attempt,
                  let data = clear.data(using: .utf8),
                  let decrypted = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
                  (decrypted["type"] as? String) == "m.room.message",
                  let content = decrypted["content"] as? [String: Any],
                  var body = content["body"] as? String else { continue }

            if let relation = content["m.relates_to"] as? [String: Any],
               relation["m.in_reply_to"] != nil {
                body = Self.stripReplyFallback(body)
            }
            let rendered = Self.render(
                msgtype: content["msgtype"] as? String, body: body,
                sender: nil, state: rooms[item.roomID]
            )

            context.amend(externalID: item.externalID, body: rendered)
            try? context.store.clearPendingDecryption(accountID: accountID, externalID: item.externalID)
            unlocked += 1
        }

        CryptoLog.write("unlocked \(unlocked) of \(pending.count)")
        return unlocked
    }

    public func stop() async {
        stopped = true
        loop?.cancel()
        loop = nil
        session.invalidateAndCancel()
    }

    // MARK: - Transport

    @discardableResult
    private func request(
        method: String, path: String, query: [String: String] = [:], body: [String: Any]? = nil
    ) async throws -> [String: Any] {
        // Paths arrive with their segments already percent-encoded, so they
        // must be installed as the encoded path. appendingPathComponent would
        // re-encode the % signs — the server then decodes once, sees a mangled
        // user or room id, and refuses it as someone else's.
        guard let url = Self.buildURL(homeserver: homeserver, encodedPath: path, query: query) else {
            throw MatrixError("could not build a URL for \(path)", status: 0)
        }

        var request = URLRequest(url: url)
        request.httpMethod = method
        if let accessToken {
            request.setValue("Bearer \(accessToken)", forHTTPHeaderField: "Authorization")
        }
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
        }

        let (data, response) = try await session.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]

        guard (200..<300).contains(status) else {
            throw MatrixError(
                (json["error"] as? String) ?? "HTTP \(status)",
                status: status,
                errorCode: json["errcode"] as? String,
                retryAfter: json["retry_after_ms"] as? Int
            )
        }
        return json
    }

    static func escape(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? value
    }

    static func segment(_ value: Substring) -> String {
        value.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed.subtracting(CharacterSet(charactersIn: "/%;"))) ?? escape(String(value))
    }

    /// Assemble a URL from an already-percent-encoded path without encoding it
    /// a second time.
    static func buildURL(homeserver: URL, encodedPath: String, query: [String: String]) -> URL? {
        guard var components = URLComponents(url: homeserver, resolvingAgainstBaseURL: false) else {
            return nil
        }
        let prefix = components.percentEncodedPath.hasSuffix("/")
            ? String(components.percentEncodedPath.dropLast())
            : components.percentEncodedPath
        let path = prefix + (encodedPath.hasPrefix("/") ? encodedPath : "/" + encodedPath)
        guard URLComponents(string: "http://h" + path)?.percentEncodedPath == path else { return nil }
        components.percentEncodedPath = path
        if !query.isEmpty {
            components.queryItems = query.map { URLQueryItem(name: $0.key, value: $0.value) }
        }
        return components.url
    }

    static func describe(_ error: Error) -> String {
        if let matrix = error as? MatrixError { return matrix.message }
        return error.localizedDescription
    }
}

public struct MatrixError: LocalizedError {
    public let message: String
    public let status: Int
    public let errorCode: String?
    /// Milliseconds the server asked us to wait, from M_LIMIT_EXCEEDED.
    public let retryAfter: Int?

    public init(_ message: String, status: Int, errorCode: String? = nil, retryAfter: Int? = nil) {
        self.message = message
        self.status = status
        self.errorCode = errorCode
        self.retryAfter = retryAfter
    }

    public var isAuthFailure: Bool {
        status == 401 || errorCode == "M_UNKNOWN_TOKEN" || errorCode == "M_MISSING_TOKEN"
    }

    public var errorDescription: String? { message }
}
