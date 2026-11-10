import Foundation

/// Live IMAP mailbox: backfills recent history on connect, then holds an IDLE
/// connection open and drains new UIDs as the server announces them.
public actor IMAPConnector: Connector {
    public nonisolated let account: Account

    private let imap: AccountConfig.ServerConfig
    private let smtp: AccountConfig.ServerConfig?
    private let mailbox: String
    private let backfill: Int
    private let displayName: String
    private let credentials: CredentialResolver

    private var client: IMAPClient?
    private var context: ConnectorContext?
    private var loop: Task<Void, Never>?
    private var stopped = false

    public init(
        account: Account, imap: AccountConfig.ServerConfig, smtp: AccountConfig.ServerConfig?,
        mailbox: String, backfill: Int, displayName: String, credentials: CredentialResolver
    ) {
        self.account = account
        self.imap = imap
        self.smtp = smtp
        self.mailbox = mailbox
        self.backfill = backfill
        self.displayName = displayName
        self.credentials = credentials
    }

    public func start(_ context: ConnectorContext) async {
        self.context = context
        stopped = false
        loop = Task { [weak self] in await self?.runLoop() }
    }

    /// Connect, sync, idle — and on any failure back off and start over.
    private func runLoop() async {
        var attempt = 0
        while !stopped && !Task.isCancelled {
            do {
                try await connectAndSync()
                attempt = 0
                while !stopped && !Task.isCancelled {
                    guard let client else { break }
                    let lines = try await client.idle()
                    guard !stopped else { break }
                    // EXISTS or RECENT means the mailbox grew.
                    if lines.contains(where: { $0.text.contains("EXISTS") || $0.text.contains("RECENT") }) {
                        try await drainNew()
                    }
                }
            } catch {
                guard !stopped else { return }
                context?.status(.error, Self.describe(error))
                await client?.close()
                client = nil
                attempt += 1
                let delay = min(60.0, pow(2.0, Double(min(attempt, 6))))
                try? await Task.sleep(for: .seconds(delay))
            }
        }
    }

    private func connectAndSync() async throws {
        guard let context else { return }
        context.status(.connecting)

        let auth = try await credentials.imapAuth()
        let client = IMAPClient(host: imap.host, port: UInt16(exactly: imap.port ?? 993) ?? 993, useTLS: true)
        try await client.connect()
        switch auth.secret {
        case .password(let password):
            try await client.login(user: auth.username, password: password)
        case .accessToken(let token):
            try await client.authenticateOAuth(user: auth.username, accessToken: token)
        }
        try await client.select(mailbox: mailbox)
        self.client = client
        context.status(.live)

        let storedValidity = context.cursor("uidvalidity")
        let storedUID = context.cursor("lastuid")
        let uidValidity = await client.uidValidity

        if let storedUID, storedValidity == uidValidity, let last = Int(storedUID) {
            if context.cursor("html-backfill") == nil {
                let total = await client.exists
                if total > 0 {
                    try await fetchAndDeliver(range: "\(max(1, total - backfill + 1)):*", byUID: false)
                }
                context.setCursor("html-backfill", "1")
            }
            try await fetchAndDeliver(range: "\(last + 1):*", byUID: true)
        } else {
            context.setCursor("html-backfill", "1")
            // First run, or UIDVALIDITY changed and the old UIDs are meaningless.
            context.setCursor("uidvalidity", uidValidity)
            let total = await client.exists
            guard total > 0 else { return }
            let from = max(1, total - backfill + 1)
            try await fetchAndDeliver(range: "\(from):*", byUID: false)
        }
    }

    private func drainNew() async throws {
        let last = context?.cursor("lastuid").flatMap(Int.init) ?? 0
        try await fetchAndDeliver(range: "\(last + 1):*", byUID: true)
    }

    private func fetchAndDeliver(range: String, byUID: Bool) async throws {
        guard let client, let context else { return }
        let fetched = try await client.fetch(range: range, byUID: byUID)

        var highestUID = context.cursor("lastuid").flatMap(Int.init) ?? 0
        for item in fetched {
            if let message = Self.convert(item, account: account) {
                context.deliver(message)
            }
            highestUID = max(highestUID, item.uid)
        }
        if highestUID > 0 {
            context.setCursor("lastuid", String(highestUID))
        }
    }

    /// Turn a fetched RFC 5322 message into the app's unified shape.
    static func convert(_ item: IMAPClient.FetchedMessage, account: Account) -> IncomingMessage? {
        let email = MIMEParser.parse(item.source)
        guard let messageID = email.messageID else { return nil }

        let sender = email.from
        let senderHandle = sender?.address.lowercased() ?? "unknown"
        var participants = Set<String>()
        for headerName in ["from", "to", "cc"] {
            for address in email.addresses(headerName) { participants.insert(address.address) }
        }

        let subject = email.subject ?? ""
        return IncomingMessage(
            externalID: messageID,
            threadKey: MIMEParser.threadKey(for: email),
            threadTitle: MIMEParser.normalizeSubject(subject).isEmpty
                ? "(no subject)" : MIMEParser.normalizeSubject(subject),
            participants: Array(participants),
            senderName: sender?.displayName ?? "Unknown",
            senderHandle: senderHandle,
            sentAt: email.date ?? Date(),
            subject: subject.isEmpty ? nil : subject,
            body: email.text,
            outbound: senderHandle == account.selfHandle.lowercased(),
            read: item.flags.contains("\\Seen"),
            attachments: email.attachments,
            html: email.html
        )
    }

    public func send(to conversation: Conversation, body: String) async throws {
        guard let smtp else {
            throw ConnectorError("\(account.label) has no SMTP settings, so replies cannot be sent")
        }
        guard let context, let thread = try context.store.conversation(id: conversation.id) else {
            throw ConnectorError("that conversation no longer exists")
        }

        let recipients = conversation.participants.filter { $0 != account.selfHandle.lowercased() }
        guard !recipients.isEmpty else { throw ConnectorError("this thread has no other recipients") }

        let last = thread.messages.last
        let subject = last?.subject.map { $0.lowercased().hasPrefix("re:") ? $0 : "Re: \($0)" }
            ?? "Re: \(conversation.title)"

        let message = MessageBuilder.reply(
            fromName: displayName,
            fromAddress: account.selfHandle,
            to: recipients,
            subject: subject,
            body: body,
            inReplyTo: last?.externalID,
            references: thread.messages.suffix(3).map(\.externalID)
        )

        let auth = try await credentials.smtpAuth()
        let client = SMTPClient(host: smtp.host, port: UInt16(exactly: smtp.port ?? 465) ?? 465)
        switch auth.secret {
        case .password(let password):
            try await client.open(user: auth.username, password: password)
        case .accessToken(let token):
            try await client.open(user: auth.username, accessToken: token)
        }
        try await client.deliver(
            envelopeFrom: account.selfHandle, recipients: recipients, message: message
        )

        // Show the reply immediately; the IMAP copy will reconcile by Message-ID.
        context.deliver(IncomingMessage(
            externalID: "<local-\(UUID().uuidString)@omnibox.local>",
            threadKey: conversation.externalID,
            threadTitle: conversation.title,
            participants: conversation.participants,
            senderName: displayName,
            senderHandle: account.selfHandle,
            sentAt: Date(),
            subject: subject,
            body: body,
            outbound: true,
            read: true
        ))
    }

    public func markRead(_ conversation: Conversation) async {
        guard let client, let context,
              let thread = try? context.store.conversation(id: conversation.id) else { return }
        for message in thread.messages where !message.outbound {
            // The UID is not kept per message, so resolve it by Message-ID.
            guard let uids = try? await client.searchMessageID(message.externalID) else { continue }
            for uid in uids {
                try? await client.addSeenFlag(uid: uid)
            }
        }
    }

    public func stop() async {
        stopped = true
        loop?.cancel()
        loop = nil
        await client?.stopIdling()
        await client?.close()
        client = nil
    }

    static func describe(_ error: Error) -> String {
        if let imapError = error as? IMAPError { return imapError.message }
        if let networkError = error as? NetworkError { return networkError.message }
        return error.localizedDescription
    }
}
