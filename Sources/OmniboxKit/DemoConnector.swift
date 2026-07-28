import Foundation

/// A credential-free account so the app is runnable and demo-able before any
/// real IMAP or Matrix credentials exist. It speaks the same Connector
/// protocol as the real ones — nothing downstream knows the difference.
public actor DemoConnector: Connector {
    public nonisolated let account: Account
    private let liveInterval: TimeInterval
    private var context: ConnectorContext?
    private var task: Task<Void, Never>?
    private var sequence = 0

    public init(account: Account, liveInterval: TimeInterval = 45) {
        self.account = account
        self.liveInterval = liveInterval
    }

    public func start(_ context: ConnectorContext) async {
        self.context = context
        context.status(.connecting)
        for message in script() { context.deliver(message) }
        context.status(.live)

        guard liveInterval > 0 else { return }
        task = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(self?.liveInterval ?? 45))
                if Task.isCancelled { return }
                await self?.emitLiveMessage()
            }
        }
    }

    private func emitLiveMessage() {
        sequence += 1
        let now = Date()
        let message: IncomingMessage
        if account.kind == .matrix {
            message = make(
                threadKey: "!engineering:demo.omnibox", title: "Engineering",
                participants: ["@ana:demo.omnibox", account.selfHandle],
                senderHandle: "@ana:demo.omnibox", senderName: "Ana Reyes", sentAt: now,
                body: "Live event #\(sequence) — error rate still flat."
            )
        } else {
            // One standing thread rather than a new one per tick, so a demo
            // left running does not bury the rest of the inbox.
            message = make(
                threadKey: "<thread-reports@demo>", title: "Automated reports",
                participants: ["reports@demo.example", account.selfHandle],
                senderHandle: "reports@demo.example", senderName: "Reports", sentAt: now,
                body: "Automated digest #\(sequence). Nothing needs your attention."
            )
        }
        context?.deliver(message)
    }

    /// Seeded history gets position-derived ids rather than time-derived ones,
    /// so relaunching the app re-delivers the same messages and the store
    /// recognises them as already present instead of duplicating the script.
    private func script() -> [IncomingMessage] {
        var messages = seededHistory()
        for index in messages.indices {
            messages[index].externalID = "\(account.id):seed:\(index)"
        }
        return messages
    }

    private func seededHistory() -> [IncomingMessage] {
        let now = Date()
        let minute: TimeInterval = 60
        let me = account.selfHandle

        if account.kind == .matrix {
            let room = "!engineering:demo.omnibox"
            let design = "!design-crit:demo.omnibox"
            return [
                make(threadKey: room, title: "Engineering",
                     participants: ["@ana:demo.omnibox", "@ravi:demo.omnibox", me],
                     senderHandle: "@ana:demo.omnibox", senderName: "Ana Reyes",
                     sentAt: now.addingTimeInterval(-47 * minute),
                     body: "Deploy of the sync worker is out on staging. Watching error rates for an hour before prod."),
                make(threadKey: room, title: "Engineering",
                     participants: ["@ana:demo.omnibox", "@ravi:demo.omnibox", me],
                     senderHandle: "@ravi:demo.omnibox", senderName: "Ravi Patel",
                     sentAt: now.addingTimeInterval(-41 * minute),
                     body: "p99 looks flat so far. The IDLE reconnect path is the one I would watch."),
                make(threadKey: room, title: "Engineering",
                     participants: ["@ana:demo.omnibox", me],
                     senderHandle: me, senderName: "You",
                     sentAt: now.addingTimeInterval(-38 * minute),
                     body: "Agreed — I added backoff there last week, it should hold.", outbound: true),
                make(threadKey: design, title: "Design crit",
                     participants: ["@mei:demo.omnibox", me],
                     senderHandle: "@mei:demo.omnibox", senderName: "Mei Lin",
                     sentAt: now.addingTimeInterval(-12 * minute),
                     body: "Put the unified feed mock in Figma. The per-source colour chip reads better than icons."),
            ]
        }

        return [
            make(threadKey: "<thread-invoice-2941@demo>", title: "Invoice 2941 is ready",
                 participants: ["billing@northwind.example", me],
                 senderHandle: "billing@northwind.example", senderName: "Northwind Billing",
                 sentAt: now.addingTimeInterval(-180 * minute),
                 body: "Your invoice for July is attached. No action is needed if you are on autopay.",
                 attachments: [Attachment(filename: "invoice-2941.pdf", mimeType: "application/pdf", size: 88_400)]),
            make(threadKey: "<thread-standup@demo>", title: "Notes from Monday sync",
                 participants: ["dana@demo.example", "omar@demo.example", me],
                 senderHandle: "dana@demo.example", senderName: "Dana Whitfield",
                 sentAt: now.addingTimeInterval(-95 * minute),
                 body: "Recap: search indexing lands this week, mobile layout slips to next sprint."),
            make(threadKey: "<thread-standup@demo>", title: "Notes from Monday sync",
                 participants: ["dana@demo.example", "omar@demo.example", me],
                 senderHandle: "omar@demo.example", senderName: "Omar Haddad",
                 sentAt: now.addingTimeInterval(-63 * minute),
                 body: "One correction — the mobile layout is only blocked on the icon set, not on the API."),
            make(threadKey: "<thread-intro@demo>", title: "Intro: you two should talk",
                 participants: ["jules@demo.example", me],
                 senderHandle: "jules@demo.example", senderName: "Jules Okafor",
                 sentAt: now.addingTimeInterval(-9 * minute),
                 body: "Connecting you with Priya, who is building something adjacent. Taking myself off the thread."),
        ]
    }

    private func make(
        threadKey: String, title: String, participants: [String], senderHandle: String,
        senderName: String, sentAt: Date, body: String, outbound: Bool = false,
        attachments: [Attachment] = []
    ) -> IncomingMessage {
        IncomingMessage(
            externalID: "\(account.id):\(threadKey):\(sentAt.millis):\(senderHandle)",
            threadKey: threadKey, threadTitle: title, participants: participants,
            senderName: senderName, senderHandle: senderHandle, sentAt: sentAt,
            subject: account.kind == .email ? title : nil,
            body: body, outbound: outbound, read: outbound, attachments: attachments
        )
    }

    public func send(to conversation: Conversation, body: String) async throws {
        let now = Date()
        context?.deliver(IncomingMessage(
            externalID: "\(account.id):\(conversation.externalID):\(now.millis):self",
            threadKey: conversation.externalID,
            threadTitle: conversation.title,
            participants: conversation.participants,
            senderName: "You",
            senderHandle: account.selfHandle,
            sentAt: now,
            subject: account.kind == .email ? conversation.title : nil,
            body: body,
            outbound: true,
            read: true
        ))
    }

    public func stop() async {
        task?.cancel()
        task = nil
    }
}
