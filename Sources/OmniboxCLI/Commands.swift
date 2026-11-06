import Foundation
import OmniboxKit

struct CLIError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

enum Paths {
    static var support: URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
        let dir = base.appendingPathComponent("Omnibox")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }
    static var store: String { support.appendingPathComponent("omnibox.sqlite").path }
    static var config: URL { support.appendingPathComponent("config.json") }
}

func securityCLIToken() -> String? {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/usr/bin/security")
    p.arguments = ["find-generic-password", "-s", "beeper-desktop-api", "-a", "beeper", "-w"]
    let out = Pipe()
    p.standardOutput = out
    p.standardError = FileHandle.nullDevice
    guard (try? p.run()) != nil else { return nil }
    p.waitUntilExit()
    guard p.terminationStatus == 0 else { return nil }
    let s = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        .trimmingCharacters(in: .whitespacesAndNewlines)
    return s.isEmpty ? nil : s
}

func isIMessageChat(_ id: String) -> Bool {
    id.contains(";-;") || id.contains(";+;")
}

struct Commands {
    let blocked: Set<String> = ["discord"]
    let imessage = IMessageReader()

    func client() throws -> BeeperClient {
        let env = ProcessInfo.processInfo.environment["BEEPER_TOKEN"]
        guard let token = (env?.isEmpty == false ? env : nil) ?? securityCLIToken() else {
            throw CLIError("no Beeper token (set BEEPER_TOKEN or add it to the keychain)")
        }
        return BeeperClient(config: .init(token: token))
    }

    func store() throws -> MessageStore { try MessageStore(path: Paths.store) }

    func outboxService(_ store: MessageStore, _ client: BeeperClient?) -> OutboxService {
        OutboxService(store: store) { item in
            try await OutboxDispatcher.dispatch(item, beeper: client, configURL: Paths.config)
        }
    }

    func accounts() async throws -> String {
        var lines = try await client().accounts().map {
            "\($0.network ?? "?")\t\($0.user?.fullName ?? $0.user?.username ?? "")\t[\($0.status ?? "")]"
        }
        if let cfg = try? Configuration.load(from: Paths.config) {
            for a in cfg.accounts where a.kind == .imap { lines.append("Mail\t\(a.address)\t[\(a.id)]") }
        }
        return lines.joined(separator: "\n")
    }

    func chats(limit: Int, unreadOnly: Bool = false, source: String? = nil) async throws -> String {
        var rows: [(Date, String)] = []
        var errors: [String] = []
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if source != "imessage" {
            do {
                for c in try await client().chats(limit: limit).items where !unreadOnly || (c.unreadCount ?? 0) > 0 {
                    let unread = (c.unreadCount ?? 0) > 0 ? "● " : "  "
                    let when = c.lastActivity.flatMap { iso.date(from: $0) ?? ISO8601DateFormatter().date(from: $0) } ?? .distantPast
                    rows.append((when, "\(unread)[\(c.network ?? "?")] \(c.title ?? "(untitled)")\t\(c.id)"))
                }
            } catch { errors.append("beeper: \(error.localizedDescription)") }
        }
        if source != "beeper" {
            do {
                for c in try imessage.chats(limit: limit) where !unreadOnly || c.unread > 0 {
                    let unread = c.unread > 0 ? "● " : "  "
                    let svc = c.service.isEmpty ? "iMessage" : c.service
                    rows.append((c.lastActivity, "\(unread)[\(svc)] \(c.title)\t\(c.guid)"))
                }
            } catch { errors.append("imessage: \(error.localizedDescription)") }
        }
        let out = rows.sorted { $0.0 > $1.0 }.prefix(limit).map(\.1) + errors
        return out.isEmpty ? "(none)" : out.joined(separator: "\n")
    }

    func read(chatID: String, limit: Int) async throws -> String {
        if isIMessageChat(chatID) {
            let iso = ISO8601DateFormatter()
            return try imessage.messages(chatGUID: chatID, limit: limit).map { m in
                let files = m.attachments.map { " [\($0.mimeType.isEmpty ? "file" : $0.mimeType): \($0.filename)]" }.joined()
                return "\(iso.string(from: m.date))  \(m.senderName): \(m.text)\(files)"
            }.joined(separator: "\n")
        }
        let c = try client()
        let page = try await c.messages(chatID: chatID)
        let sorted = page.items.sorted { ($0.timestamp ?? "") < ($1.timestamp ?? "") }
        return sorted.suffix(limit).map { m in
            let who = (m.isSender ?? false) ? "me" : (m.senderName ?? "?")
            let files = (m.attachments ?? []).map { " [\($0.type ?? "file"): \($0.fileName ?? $0.srcURL ?? "")]" }.joined()
            return "\(m.timestamp ?? "")  \(who): \(m.text ?? "")\(files)"
        }.joined(separator: "\n")
    }

    func draft(chatID: String, body: String, createdBy: String) async throws -> String {
        if isIMessageChat(chatID) {
            guard let chat = try imessage.chat(guid: chatID) else { throw CLIError("no iMessage chat \(chatID)") }
            let item = try await OutboxService(store: try store()) { _ in }
                .draft(accountID: "imessage", conversationID: chatID, conversationExternalID: chatID,
                       conversationTitle: chat.title, network: "iMessage", body: body, createdBy: createdBy)
            return "queued \(item.id) [pending] to iMessage · \(chat.title). Chang must approve it (omnibox approve \(item.id) or the app's Approvals view)."
        }
        let chat = try await client().chat(id: chatID)
        let net = chat.network ?? "?"
        let item = try await OutboxService(store: try store()) { _ in }
            .draft(accountID: "beeper", conversationID: chatID, conversationExternalID: chatID,
                   conversationTitle: chat.title ?? chatID, network: net, body: body, createdBy: createdBy)
        let note = blocked.contains(net.lowercased()) ? " — note: \(net) sends are blocked, approval will refuse it" : ""
        return "queued \(item.id) [pending] to \(net) · \(chat.title ?? chatID)\(note). Chang must approve it (omnibox approve \(item.id) or the app's Approvals view)."
    }

    func draftEmail(account: String, to: [String], cc: [String], subject: String, body: String, createdBy: String) async throws -> String {
        guard let acct = try mailAccounts(matching: account).first else { throw CLIError("no account") }
        guard acct.smtp != nil else { throw CLIError("\(acct.address) cannot send (no SMTP settings)") }
        guard !to.isEmpty else { throw CLIError("email needs at least one recipient") }
        let env = MailEnvelope(to: to, cc: cc, subject: subject)
        return try await queueEmail(acct, env, body: body, createdBy: createdBy)
    }

    func draftReply(account: String, uid: Int, body: String, replyAll: Bool, createdBy: String) async throws -> String {
        guard let acct = try mailAccounts(matching: account).first else { throw CLIError("no account") }
        guard acct.smtp != nil else { throw CLIError("\(acct.address) cannot send (no SMTP settings)") }
        let c = try await open(acct)
        let msgs = try await c.fetch(range: String(uid), byUID: true)
        await c.logout()
        guard let m = msgs.first else { throw CLIError("uid \(uid) not found in \(acct.address)") }
        let e = MIMEParser.parse(m.source)
        let me = acct.address.lowercased()
        let replyTo = e.addresses("reply-to").isEmpty ? [e.from].compactMap { $0 } : e.addresses("reply-to")
        var to = replyTo.map(\.address).filter { $0.lowercased() != me }
        if to.isEmpty { to = e.addresses("to").map(\.address).filter { $0.lowercased() != me } }
        if to.isEmpty { to = e.addresses("to").map(\.address) }
        guard !to.isEmpty else { throw CLIError("could not work out who to reply to") }
        var cc: [String] = []
        if replyAll {
            cc = (e.addresses("to") + e.addresses("cc")).map(\.address)
                .filter { a in a.lowercased() != me && !to.contains { $0.lowercased() == a.lowercased() } }
        }
        let subj = e.subject ?? ""
        let env = MailEnvelope(
            to: to, cc: cc,
            subject: subj.lowercased().hasPrefix("re:") ? subj : "Re: \(subj)",
            inReplyTo: e.messageID, references: (e.references + [e.messageID].compactMap { $0 }).suffix(10)
        )
        return try await queueEmail(acct, env, body: body, createdBy: createdBy)
    }

    private func queueEmail(_ acct: AccountConfig, _ env: MailEnvelope, body: String, createdBy: String) async throws -> String {
        let title = "\(env.subject) → \(env.to.joined(separator: ", "))"
        let item = try await OutboxService(store: try store()) { _ in }
            .draft(accountID: acct.id, conversationID: env.inReplyTo ?? "new-\(UUID().uuidString)",
                   conversationExternalID: env.inReplyTo ?? "", conversationTitle: title,
                   network: "Mail", body: body, createdBy: createdBy, envelope: env)
        let cc = env.cc.isEmpty ? "" : " cc \(env.cc.joined(separator: ", "))"
        return "queued \(item.id) [pending] email from \(acct.address) to \(env.to.joined(separator: ", "))\(cc), subject \"\(env.subject)\". Chang must approve it (omnibox approve \(item.id) or the app's Approvals view)."
    }

    func markRead(chatIDs: [String], all: Bool, source: String?) throws -> String {
        guard all || !chatIDs.isEmpty else { throw CLIError("pass chat_ids, or all: true") }
        let kind: AccountKind? = switch source?.lowercased() {
        case "mail", "email": .email
        case "chats", "chat": .matrix
        default: nil
        }
        let found = try store().unreadConversations(kind: kind, externalIDs: all ? nil : chatIDs)
        guard !found.isEmpty else { return "Nothing to mark: no unread conversations matched." }
        try ReadRequests.enqueue(found.map(\.id), in: Paths.support)
        let names = found.prefix(12).map { "\($0.title) (\($0.unread))" }.joined(separator: ", ")
        let more = found.count > 12 ? " and \(found.count - 12) more" : ""
        return "Marked \(found.count) conversation\(found.count == 1 ? "" : "s") as read in Birdsong: \(names)\(more). Birdsong also sends read receipts where the network supports them."
    }

    func outbox(pendingOnly: Bool) throws -> String {
        let s = try store()
        let items = pendingOnly ? try s.outbox(status: .pending) : try s.outbox()
        if items.isEmpty { return "(empty)" }
        return items.map { i in
            var line = "\(i.id)  [\(i.status.rawValue)]  \(i.network ?? "?") · \(i.conversationTitle)"
            if let env = i.envelope, !env.cc.isEmpty { line += "  cc \(env.cc.joined(separator: ", "))" }
            line += "\n    " + i.body.replacingOccurrences(of: "\n", with: "\n    ")
            if let e = i.error { line += "\n    error: \(e)" }
            return line
        }.joined(separator: "\n")
    }

    func approve(id: String) async throws -> String {
        let s = try store()
        let done = try await outboxService(s, try? client()).approve(id: id)
        return "sent \(done.id) → \(done.network ?? "?")"
    }

    func reject(id: String) async throws -> String {
        let s = try store()
        try await outboxService(s, nil).reject(id: id)
        return "rejected \(id)"
    }

    func events(days: Int) async throws -> String {
        let reader = CalendarReader()
        let links = CalendarLinks(directory: Paths.support)
        let linked = await links.all()
        if CalendarReader.access == .notDetermined && linked.isEmpty { _ = await reader.requestAccess() }
        guard CalendarReader.access == .granted || !linked.isEmpty else {
            throw CLIError("no calendar is connected; open Omnibox › Calendar and link Google, Outlook or the Calendar app")
        }
        let start = Calendar.current.startOfDay(for: Date())
        let end = Calendar.current.date(byAdding: .day, value: max(days, 1), to: start) ?? start
        var events = reader.events(from: start, to: end)
        let (remote, errors) = await links.events(from: start, to: end)
        var seen = Set(events.map { "\($0.title.lowercased())|\(Int($0.start.timeIntervalSince1970 / 60))" })
        events += remote.filter { seen.insert("\($0.title.lowercased())|\(Int($0.start.timeIntervalSince1970 / 60))").inserted }
        events.sort { $0.start < $1.start }
        let day = DateFormatter(); day.dateFormat = "EEE MMM d"
        let time = DateFormatter(); time.dateFormat = "h:mm a"
        var lines = events.map { e in
            let when = e.allDay ? "\(day.string(from: e.start)) all day" : "\(day.string(from: e.start)) \(time.string(from: e.start))–\(time.string(from: e.end))"
            var line = "\(when)  \(e.title)  [\(e.calendar)]"
            if let loc = e.location, !loc.isEmpty { line += "  @ \(loc)" }
            return line
        }
        if lines.isEmpty { lines = ["No events in the next \(days) days."] }
        lines += errors.map { "(could not read \($0))" }
        return lines.joined(separator: "\n")
    }

    func mailAccounts(matching filter: String?) throws -> [AccountConfig] {
        let cfg = try Configuration.load(from: Paths.config)
        let all = cfg.accounts.filter { $0.kind == .imap }
        guard let f = filter?.lowercased(), !f.isEmpty else { return all }
        let hit = all.filter { $0.id.lowercased().contains(f) || $0.address.lowercased().contains(f) || $0.label.lowercased().contains(f) }
        if hit.isEmpty { throw CLIError("no mail account matches \(f)") }
        return hit
    }

    private func open(_ acct: AccountConfig) async throws -> IMAPClient {
        guard let imap = acct.imap else { throw CLIError("\(acct.address) has no IMAP settings") }
        let auth = try await CredentialResolver(config: acct).imapAuth()
        let c = IMAPClient(host: imap.host, port: UInt16(imap.port ?? 993))
        try await c.connect()
        switch auth.secret {
        case .accessToken(let t): try await c.authenticateOAuth(user: auth.username, accessToken: t)
        case .password(let p): try await c.login(user: auth.username, password: p)
        }
        _ = try await c.select(mailbox: acct.mailbox ?? "INBOX")
        return c
    }

    func mail(account: String?, limit: Int) async throws -> String {
        var out: [String] = []
        for acct in try mailAccounts(matching: account) {
            do {
                let c = try await open(acct)
                let total = await c.exists
                guard total > 0 else { out.append("## \(acct.address)\n(empty)"); await c.logout(); continue }
                let first = max(1, total - limit + 1)
                let msgs = try await c.fetch(range: "\(first):\(total)", byUID: false)
                await c.logout()
                out.append("## \(acct.address)  [\(acct.id)]")
                for m in msgs.sorted(by: { $0.uid > $1.uid }) {
                    let e = MIMEParser.parse(m.source)
                    let unread = m.flags.contains("\\Seen") ? "  " : "● "
                    let date = e.date.map { ISO8601DateFormatter().string(from: $0) } ?? ""
                    out.append("\(unread)uid \(m.uid)  \(date)  \(e.from?.displayName ?? "?") — \(e.subject ?? "(no subject)")")
                }
            } catch {
                out.append("## \(acct.address)\nerror: \(error.localizedDescription)")
            }
        }
        return out.joined(separator: "\n")
    }

    func readMail(account: String, uid: Int, maxChars: Int = 8000) async throws -> String {
        guard let acct = try mailAccounts(matching: account).first else { throw CLIError("no account") }
        let c = try await open(acct)
        let msgs = try await c.fetch(range: String(uid), byUID: true)
        await c.logout()
        guard let m = msgs.first else { throw CLIError("uid \(uid) not found in \(acct.address)") }
        let e = MIMEParser.parse(m.source)
        var lines = [
            "From: \(e.from.map { "\($0.displayName) <\($0.address)>" } ?? "?")",
            "To: \(e.addresses("to").map(\.address).joined(separator: ", "))",
            "Subject: \(e.subject ?? "")",
            "Date: \(e.header("date") ?? "")",
        ]
        if !e.attachments.isEmpty {
            lines.append("Attachments: " + e.attachments.map { "\($0.filename) (\($0.mimeType), \($0.size) B)" }.joined(separator: "; "))
        }
        lines.append("")
        var raw = e.text
        for (k, v) in ["&zwnj;": "", "&nbsp;": " ", "&amp;": "&", "&lt;": "<", "&gt;": ">", "&quot;": "\"", "&#39;": "'", "\u{200C}": "", "\u{00A0}": " "] {
            raw = raw.replacingOccurrences(of: k, with: v)
        }
        let text = raw.components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .split(whereSeparator: \.isEmpty).map { $0.joined(separator: "\n") }.joined(separator: "\n\n")
        lines.append(String(text.prefix(maxChars)))
        return lines.joined(separator: "\n")
    }
}
