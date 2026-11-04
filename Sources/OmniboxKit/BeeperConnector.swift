import Foundation

/// Brings every network Beeper bridges — Discord, Instagram, WhatsApp,
/// Facebook, LinkedIn, Matrix — into the unified store through one account.
/// v0 is poll-based over the local REST API; a later pass can switch to the
/// `/v1/ws` event stream. It reuses the `.matrix` kind so no schema change is
/// needed yet; the bridged network's name is carried in the conversation title.
public actor BeeperConnector: Connector {
    public nonisolated let account: Account
    private let client: BeeperClient
    private let pollInterval: TimeInterval
    private let backfillChats: Int
    private var context: ConnectorContext?
    private var task: Task<Void, Never>?
    private var lastActivity: [String: String] = [:]

    public init(
        account: Account,
        client: BeeperClient,
        pollInterval: TimeInterval = 20,
        backfillChats: Int = 50
    ) {
        self.account = account
        self.client = client
        self.pollInterval = pollInterval
        self.backfillChats = backfillChats
    }

    public func start(_ context: ConnectorContext) async {
        self.context = context
        context.status(.connecting)
        do {
            try await backfill()
            context.status(.live)
        } catch {
            context.status(.error, "\(error.localizedDescription)")
            return
        }
        guard pollInterval > 0 else { return }
        task = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(self?.pollInterval ?? 20))
                if Task.isCancelled { return }
                await self?.pollOnce()
            }
        }
    }

    public func stop() async {
        task?.cancel()
        task = nil
    }

    private func backfill() async throws {
        let chats = try await client.chats(limit: backfillChats)
        for chat in chats.items {
            lastActivity[chat.id] = chat.lastActivity
            await registerAvatars(chat)
            let page = try await client.messages(chatID: chat.id)
            for msg in page.items { deliver(msg, in: chat, page: page.items, repair: true) }
        }
    }

    /// Re-scan recent chats and deliver anything new. `ingest` dedupes on the
    /// message's stable id, so re-delivering seen messages is harmless.
    private func pollOnce() async {
        guard let chats = try? await client.chats(limit: backfillChats) else { return }
        for chat in chats.items {
            let changed = lastActivity[chat.id] != chat.lastActivity
            lastActivity[chat.id] = chat.lastActivity
            guard changed || (chat.unreadCount ?? 0) > 0 else { continue }
            await registerAvatars(chat)
            guard let page = try? await client.messages(chatID: chat.id) else { continue }
            for msg in page.items { deliver(msg, in: chat, page: page.items) }
        }
    }

    static func avatarURL(_ raw: String?) -> URL? {
        guard let raw, !raw.isEmpty else { return nil }
        if raw.hasPrefix("/") { return URL(fileURLWithPath: raw) }
        return URL(string: raw)
    }

    private func registerAvatars(_ chat: BeeperChat) async {
        let people = chat.participants?.items ?? []
        var pairs: [(String, URL)] = people.compactMap { u in
            guard let id = u.id, let url = Self.avatarURL(u.imgURL) else { return nil }
            return (id, url)
        }
        let chatImage = Self.avatarURL(chat.imgURL)
            ?? (chat.type == "single" ? people.first { $0.isSelf != true }.flatMap { Self.avatarURL($0.imgURL) } : nil)
        if let chatImage { pairs.append((chat.id, chatImage)) }
        guard !pairs.isEmpty else { return }
        await MainActor.run {
            for (handle, url) in pairs { AvatarDirectory.shared.register(handle: handle, url: url, bearer: nil) }
        }
    }

    private func deliver(_ msg: BeeperMessage, in chat: BeeperChat, page: [BeeperMessage] = [], repair: Bool = false) {
        let raw = msg.text ?? ""
        guard !raw.isEmpty || !(msg.attachments ?? []).isEmpty else { return }
        var body = MessageText.plain(raw)
        if let linked = msg.linkedMessageID, let original = page.first(where: { $0.id == linked }), let quoted = original.text {
            let who = (original.isSender ?? false) ? "You" : (original.senderName ?? "?")
            body = MessageText.withReply(body, quoting: who, quoted)
        }
        if repair, body != raw { context?.amend(externalID: msg.id, body: body) }
        let network = (chat.network ?? account.label).capitalized
        let title = chat.title.map { "\(network) · \($0)" } ?? network
        context?.deliver(IncomingMessage(
            externalID: msg.id,
            threadKey: chat.id,
            threadTitle: title,
            participants: [msg.senderName ?? msg.senderID ?? "", account.selfHandle].filter { !$0.isEmpty },
            senderName: msg.senderName ?? "Unknown",
            senderHandle: msg.senderID ?? "",
            sentAt: Self.parse(msg.timestamp) ?? Date(),
            body: body,
            outbound: msg.isSender ?? false,
            read: !(msg.isUnread ?? false),
            attachments: (msg.attachments ?? []).map {
                Attachment(
                    filename: $0.fileName ?? ($0.id ?? "attachment"),
                    mimeType: $0.mimeType ?? "application/octet-stream",
                    size: Int($0.fileSize ?? 0),
                    url: $0.srcURL
                )
            }
        ))
        let reactions = (msg.reactions ?? []).compactMap { r -> String? in
            guard let key = r.reactionKey, !key.isEmpty else { return nil }
            return r.emoji == false ? ":\(key):" : key
        }
        context?.react(externalID: msg.id, reactions: reactions)
    }

    public func send(to conversation: Conversation, body: String) async throws {
        _ = try await client.send(chatID: conversation.externalID, text: body)
        Task { await self.refresh(chatID: conversation.externalID, expecting: body) }
    }

    private func refresh(chatID: String, expecting body: String) async {
        for delay in [0.4, 1.0, 2.0, 4.0] {
            try? await Task.sleep(for: .seconds(delay))
            guard let chat = try? await client.chat(id: chatID),
                  let page = try? await client.messages(chatID: chatID) else { continue }
            for msg in page.items { deliver(msg, in: chat, page: page.items) }
            lastActivity[chatID] = chat.lastActivity
            if page.items.contains(where: { $0.isSender == true && ($0.text ?? "").contains(body.prefix(40)) }) { return }
        }
    }

    public func markRead(_ conversation: Conversation) async {
        try? await client.markRead(chatID: conversation.externalID)
    }

    static func parse(_ s: String?) -> Date? {
        guard let s else { return nil }
        let frac = ISO8601DateFormatter()
        frac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let d = frac.date(from: s) { return d }
        return ISO8601DateFormatter().date(from: s)
    }
}
