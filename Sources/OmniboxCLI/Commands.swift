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
        var lines: [String] = []
        do {
            lines += try await client().accounts().map {
                "chat  \($0.network ?? "?")  \($0.user?.fullName ?? $0.user?.username ?? "")  [\($0.status ?? "")]"
            }
        } catch { lines.append("chat  Beeper unavailable: \(error.localizedDescription)") }
        if IMessageReader.hasAccess { lines.append("chat  iMessage/SMS  (Messages app)") }
        if let cfg = try? Configuration.load(from: Paths.config) {
            for a in cfg.accounts where a.kind == .imap {
                lines.append("mail  account=\(a.id)  \(a.address)\(a.smtp == nil ? "  (read-only, cannot send)" : "")")
            }
        }
        return lines.isEmpty ? "(no accounts connected)" : lines.joined(separator: "\n")
    }

    struct ChatRow {
        var candidate: ChatCandidate
        var snippet: String?
    }

    func beeperChats(limit: Int) async throws -> [BeeperChat] {
        let c = try client()
        do { return try await c.chats(limit: limit).items } catch where limit > 50 {
            return try await c.chats(limit: 50).items
        }
    }

    func chatRows(source: String?, network: String?, limit: Int) async -> (rows: [ChatRow], errors: [String]) {
        let imsg = ["imessage", "sms", "rcs", "messages"]
        var src = (source ?? "all").lowercased()
        var net = network?.lowercased()
        if imsg.contains(src) { src = "imessage" } else if !["all", "beeper", ""].contains(src) { net = net ?? src; src = "all" }
        if let n = net, imsg.contains(n) { src = "imessage"; net = (n == "sms" || n == "rcs") ? n : nil }
        var rows: [ChatRow] = []
        var errors: [String] = []
        if src != "imessage" {
            do {
                for c in try await beeperChats(limit: limit) {
                    let aliases = (c.participants?.items ?? []).filter { $0.isSelf != true }
                        .compactMap { $0.fullName ?? $0.username }
                    rows.append(ChatRow(candidate: ChatCandidate(
                        id: c.id, title: c.title ?? "(untitled)", network: c.network ?? "Beeper",
                        lastActivity: AgentFormat.parseISO(c.lastActivity) ?? .distantPast,
                        unread: c.unreadCount ?? 0, aliases: aliases)))
                }
            } catch { errors.append("(Beeper chats unavailable: \(error.localizedDescription))") }
        }
        if src != "beeper" {
            do {
                for c in try imessage.chats(limit: limit) {
                    rows.append(ChatRow(candidate: ChatCandidate(
                        id: c.guid, title: c.title, network: c.service.isEmpty ? "iMessage" : c.service,
                        lastActivity: c.lastActivity, unread: c.unread, aliases: c.participants)))
                }
            } catch { errors.append("(iMessage unavailable: \(error.localizedDescription))") }
        }
        if let net, !net.isEmpty { rows = rows.filter { $0.candidate.network.lowercased().contains(net) } }
        rows.sort { $0.candidate.lastActivity > $1.candidate.lastActivity }
        return (rows, errors)
    }

    func addSnippets(_ rows: [ChatRow]) -> [ChatRow] {
        var previews: [String: String] = [:]
        if let feed = try? store().feed(FeedQuery(limit: 500)) {
            for f in feed where !f.preview.isEmpty {
                let who = f.lastOutbound ? "me" : f.previewSender
                previews[f.conversation.externalID] = who.isEmpty ? f.preview : "\(who): \(f.preview)"
            }
        }
        return rows.map { r in
            var r = r
            if isIMessageChat(r.candidate.id) {
                if let m = (try? imessage.messages(chatGUID: r.candidate.id, limit: 1))?.last {
                    r.snippet = "\(m.senderName): \(m.text.isEmpty ? "[attachment]" : m.text)"
                }
            } else {
                r.snippet = previews[r.candidate.id]
            }
            return r
        }
    }

    func chatLine(_ r: ChatRow) -> String {
        let c = r.candidate
        let unread = c.unread > 0 ? "● \(c.unread) unread · " : ""
        var line = "\(unread)[\(c.network)] \(c.title) · \(AgentFormat.when(c.lastActivity)) · id=\(c.id)"
        if let s = r.snippet, !s.isEmpty { line += "\n    " + AgentFormat.snippet(s, width: 110) }
        return line
    }

    func chats(limit: Int, unreadOnly: Bool = false, source: String? = nil, network: String? = nil, query: String? = nil) async throws -> String {
        let filtered = unreadOnly || network != nil || query != nil
        var (rows, errors) = await chatRows(source: source, network: network, limit: filtered ? max(limit, 100) : limit)
        if unreadOnly { rows = rows.filter { $0.candidate.unread > 0 } }
        if let q = query, !q.isEmpty {
            let ranked = ChatMatcher.rank(q, rows.map(\.candidate)).filter { $0.score >= 40 }
            let byID = Dictionary(rows.map { ($0.candidate.id, $0) }, uniquingKeysWith: { a, _ in a })
            let hits = ranked.compactMap { byID[$0.candidate.id] }
            if hits.isEmpty {
                let near = ChatMatcher.closest(q, rows.map(\.candidate), limit: 5).map(AgentFormat.describe)
                return (["No chat title matched \"\(q)\"." + (near.isEmpty ? "" : " Closest: " + near.joined(separator: "; ")),
                         "To find messages by content or sender, use search."] + errors).joined(separator: "\n")
            }
            rows = hits
        }
        let total = rows.count
        let shown = addSnippets(Array(rows.prefix(limit)))
        var out = shown.map(chatLine)
        if shown.isEmpty { out = [unreadOnly ? "No unread chats." : "(no chats)"] }
        if total > shown.count { out.append("(\(total - shown.count) more; raise limit or pass query)") }
        return (out + errors).joined(separator: "\n")
    }

    func resolveChat(_ query: String, strict: Bool) async throws -> (ChatCandidate, others: [ChatCandidate]) {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { throw CLIError("chat is empty: pass a chat id from list_chats/search, or a chat name") }
        if isIMessageChat(q), let c = try? imessage.chat(guid: q) {
            return (ChatCandidate(id: c.guid, title: c.title, network: c.service.isEmpty ? "iMessage" : c.service,
                                  lastActivity: c.lastActivity, unread: c.unread), [])
        }
        if q.contains(":"), !q.contains(" "), let c = try? await client().chat(id: q) {
            return (ChatCandidate(id: c.id, title: c.title ?? c.id, network: c.network ?? "Beeper",
                                  lastActivity: AgentFormat.parseISO(c.lastActivity) ?? .distantPast, unread: c.unreadCount ?? 0), [])
        }
        let (rows, errors) = await chatRows(source: nil, network: nil, limit: 200)
        let note = errors.isEmpty ? "" : " " + errors.joined(separator: " ")
        switch ChatMatcher.resolve(q, in: rows.map(\.candidate), strict: strict) {
        case .found(let c, let others): return (c, others)
        case .ambiguous(let list):
            throw CLIError("\"\(q)\" matches several chats; retry with one id: " + list.map(AgentFormat.describe).joined(separator: "; ") + note)
        case .none(let closest):
            let near = closest.isEmpty ? "" : " Closest: " + closest.map(AgentFormat.describe).joined(separator: "; ") + "."
            throw CLIError("No chat matched \"\(q)\".\(near) Use list_chats query=… or search to find it.\(note)")
        }
    }

    func read(chat: String, limit: Int) async throws -> String {
        let (c, others) = try await resolveChat(chat, strict: false)
        var lines = ["\(c.title) [\(c.network)] id=\(c.id)\(c.unread > 0 ? " · \(c.unread) unread" : "")"]
        if !others.isEmpty { lines.append("(also matched: " + others.map(AgentFormat.describe).joined(separator: "; ") + ")") }
        if isIMessageChat(c.id) {
            let msgs = try imessage.messages(chatGUID: c.id, limit: limit)
            lines += msgs.map { m in
                let files = m.attachments.map { " [\($0.mimeType.isEmpty ? "file" : $0.mimeType): \($0.filename)]" }.joined()
                return "\(AgentFormat.when(m.date))  \(m.senderName): \(m.text)\(files)"
            }
            if msgs.isEmpty { lines.append("(no messages)") }
            return lines.joined(separator: "\n")
        }
        let page = try await client().messages(chatID: c.id)
        let sorted = page.items.sorted { (AgentFormat.parseISO($0.timestamp) ?? .distantPast) < (AgentFormat.parseISO($1.timestamp) ?? .distantPast) }
        lines += sorted.suffix(limit).map { m in
            let who = (m.isSender ?? false) ? "me" : (m.senderName ?? "?")
            let files = (m.attachments ?? []).map { " [\($0.type ?? "file"): \($0.fileName ?? "attachment")]" }.joined()
            return "\(AgentFormat.parseISO(m.timestamp).map { AgentFormat.when($0) } ?? "?")  \(who): \(m.text ?? "")\(files)"
        }
        if sorted.isEmpty { lines.append("(no messages)") }
        return lines.joined(separator: "\n")
    }

    func draft(chat: String, body: String, createdBy: String) async throws -> String {
        guard !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw CLIError("body is empty") }
        let chatID = try await resolveChat(chat, strict: true).0.id
        if isIMessageChat(chatID) {
            guard let chat = try imessage.chat(guid: chatID) else { throw CLIError("no iMessage chat \(chatID)") }
            let item = try await OutboxService(store: try store()) { _ in }
                .draft(accountID: "imessage", conversationID: chatID, conversationExternalID: chatID,
                       conversationTitle: chat.title, network: "iMessage", body: body, createdBy: createdBy)
            return "Queued draft \(item.id) [pending] to iMessage · \(chat.title). Not sent: Chang approves it in Birdsong's Drafts."
        }
        let chat = try await client().chat(id: chatID)
        let net = chat.network ?? "?"
        let item = try await OutboxService(store: try store()) { _ in }
            .draft(accountID: "beeper", conversationID: chatID, conversationExternalID: chatID,
                   conversationTitle: chat.title ?? chatID, network: net, body: body, createdBy: createdBy)
        let note = blocked.contains(net.lowercased()) ? " Note: \(net) sends are blocked, so approval will refuse it." : ""
        return "Queued draft \(item.id) [pending] to \(net) · \(chat.title ?? chatID). Not sent: Chang approves it in Birdsong's Drafts.\(note)"
    }

    func draftEmail(account: String?, to: [String], cc: [String], subject: String, body: String, createdBy: String) async throws -> String {
        let acct = try sendingAccount(account)
        guard !to.isEmpty else { throw CLIError("to is empty: pass at least one recipient address") }
        let bad = (to + cc).filter { !$0.contains("@") }
        guard bad.isEmpty else { throw CLIError("not email addresses: \(bad.joined(separator: ", ")). Look the address up with search first.") }
        let env = MailEnvelope(to: to, cc: cc, subject: subject)
        return try await queueEmail(acct, env, body: body, createdBy: createdBy)
    }

    func sendingAccount(_ account: String?) throws -> AccountConfig {
        let all = try mailAccounts(matching: account)
        if account == nil || account?.isEmpty == true, all.count > 1 {
            throw CLIError("pass account: one of " + all.map { "\($0.id) (\($0.address))" }.joined(separator: ", "))
        }
        guard let acct = all.first else { throw CLIError("no mail account is set up") }
        guard acct.smtp != nil else { throw CLIError("\(acct.address) cannot send (no SMTP settings); pick another account") }
        return acct
    }

    func draftReply(account: String?, uid: Int?, messageID: String?, body: String, replyAll: Bool, createdBy: String) async throws -> String {
        let (acct, uid, m) = try await fetchOne(account: account, uid: uid, messageID: messageID)
        guard acct.smtp != nil else { throw CLIError("\(acct.address) cannot send (no SMTP settings)") }
        let e = MIMEParser.parse(m.source)
        let me = acct.address.lowercased()
        let replyTo = e.addresses("reply-to").isEmpty ? [e.from].compactMap { $0 } : e.addresses("reply-to")
        var to = replyTo.map(\.address).filter { $0.lowercased() != me }
        if to.isEmpty { to = e.addresses("to").map(\.address).filter { $0.lowercased() != me } }
        if to.isEmpty { to = e.addresses("to").map(\.address) }
        guard !to.isEmpty else { throw CLIError("could not work out who to reply to for uid \(uid); use draft_email with explicit to") }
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
        guard !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw CLIError("body is empty") }
        let title = "\(env.subject) → \(env.to.joined(separator: ", "))"
        let item = try await OutboxService(store: try store()) { _ in }
            .draft(accountID: acct.id, conversationID: env.inReplyTo ?? "new-\(UUID().uuidString)",
                   conversationExternalID: env.inReplyTo ?? "", conversationTitle: title,
                   network: "Mail", body: body, createdBy: createdBy, envelope: env)
        let cc = env.cc.isEmpty ? "" : " cc \(env.cc.joined(separator: ", "))"
        return "Queued draft \(item.id) [pending] email from \(acct.address) to \(env.to.joined(separator: ", "))\(cc), subject \"\(env.subject)\". Not sent: Chang approves it in Birdsong's Drafts."
    }

    func markRead(targets: [String], all: Bool, source: String?) throws -> String {
        guard all || !targets.isEmpty else { throw CLIError("pass chats (ids or names from list_chats), or all: true") }
        let kind: AccountKind? = switch source?.lowercased() {
        case "mail", "email": .email
        case "chats", "chat": .matrix
        default: nil
        }
        let s = try store()
        let unread = try s.unreadConversations(kind: kind)
        var found: [MessageStore.UnreadConversation] = []
        var missed: [String] = []
        if all {
            found = unread
        } else {
            let cands = unread.map {
                ChatCandidate(id: $0.id, title: $0.title, network: $0.kind == .email ? "Mail" : "chat", lastActivity: .distantPast, unread: $0.unread)
            }
            for t in targets {
                let direct = try s.unreadConversations(kind: kind, externalIDs: [t])
                var matched = direct
                if direct.isEmpty, case .found(let c, _) = ChatMatcher.resolve(t, in: cands, strict: true),
                   let u = unread.first(where: { $0.id == c.id }) {
                    matched = [u]
                }
                if matched.isEmpty { missed.append(t) }
                for u in matched where !found.contains(where: { $0.id == u.id }) { found.append(u) }
            }
        }
        var out: String
        if found.isEmpty {
            out = "Nothing marked: no unread conversation matched."
        } else {
            try ReadRequests.enqueue(found.map(\.id), in: Paths.support)
            let names = found.prefix(12).map { "\($0.title) (\($0.unread))" }.joined(separator: ", ")
            let more = found.count > 12 ? " and \(found.count - 12) more" : ""
            out = "Marked \(found.count) conversation\(found.count == 1 ? "" : "s") as read in Birdsong: \(names)\(more)."
        }
        if !missed.isEmpty {
            out += " Not marked (already read, not synced into Birdsong, or no single match): \(missed.joined(separator: ", "))."
        }
        return out
    }

    func outbox(pendingOnly: Bool, limit: Int = 20) throws -> String {
        let s = try store()
        let items = pendingOnly ? try s.outbox(status: .pending) : try s.outbox()
        if items.isEmpty { return pendingOnly ? "No pending drafts." : "(outbox empty)" }
        var lines = items.prefix(limit).map { i in
            var line = "\(i.id)  [\(i.status.rawValue)]  \(i.network ?? "?") · \(i.conversationTitle)"
            if let env = i.envelope, !env.cc.isEmpty { line += "  cc \(env.cc.joined(separator: ", "))" }
            line += "\n    " + i.body.replacingOccurrences(of: "\n", with: "\n    ")
            if let e = i.error { line += "\n    error: \(e)" }
            return line
        }
        if items.count > limit { lines.append("(\(items.count - limit) older; raise limit)") }
        return lines.joined(separator: "\n")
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
        guard let f = filter?.lowercased().trimmingCharacters(in: .whitespaces), !f.isEmpty, f != "all" else { return all }
        let exact = all.filter { $0.id.lowercased() == f || $0.address.lowercased() == f || $0.label.lowercased() == f }
        if !exact.isEmpty { return exact }
        let hit = all.filter { $0.id.lowercased().contains(f) || $0.address.lowercased().contains(f) || $0.label.lowercased().contains(f) }
        if hit.isEmpty {
            throw CLIError("no mail account matches \"\(f)\"; accounts: " + all.map { "\($0.id) (\($0.address))" }.joined(separator: ", "))
        }
        return hit
    }

    private func open(_ acct: AccountConfig) async throws -> IMAPClient {
        guard let imap = acct.imap else { throw CLIError("\(acct.address) has no IMAP settings") }
        let auth = try await CredentialResolver(config: acct).imapAuth()
        let c = IMAPClient(host: imap.host, port: UInt16(exactly: imap.port ?? 993) ?? 993)
        try await c.connect()
        switch auth.secret {
        case .accessToken(let t): try await c.authenticateOAuth(user: auth.username, accessToken: t)
        case .password(let p): try await c.login(user: auth.username, password: p)
        }
        _ = try await c.select(mailbox: acct.mailbox ?? "INBOX")
        return c
    }

    static func cleanMailText(_ text: String) -> String {
        var raw = text
        for (k, v) in ["&zwnj;": "", "&nbsp;": " ", "&amp;": "&", "&lt;": "<", "&gt;": ">", "&quot;": "\"", "&#39;": "'", "\u{200C}": "", "\u{00A0}": " ", "\u{034F}": ""] {
            raw = raw.replacingOccurrences(of: k, with: v)
        }
        return raw.components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .split(whereSeparator: \.isEmpty).map { $0.joined(separator: "\n") }.joined(separator: "\n\n")
    }

    func mail(account: String?, limit: Int, unreadOnly: Bool = false) async throws -> String {
        var out: [String] = []
        for acct in try mailAccounts(matching: account) {
            do {
                let c = try await open(acct)
                let total = await c.exists
                guard total > 0 else { out.append("## account=\(acct.id)  \(acct.address)\n(empty)"); await c.logout(); continue }
                let span = unreadOnly ? min(max(limit * 3, 30), 60) : limit
                let first = max(1, total - span + 1)
                let msgs = try await c.fetch(range: "\(first):\(total)", byUID: false)
                await c.logout()
                out.append("## account=\(acct.id)  \(acct.address)")
                var shown = 0
                for m in msgs.sorted(by: { $0.uid > $1.uid }) {
                    let seen = m.flags.contains("\\Seen")
                    if unreadOnly && seen { continue }
                    guard shown < limit else { break }
                    shown += 1
                    let e = MIMEParser.parse(m.source)
                    let from = e.from.map { a in a.name.map { "\($0) <\(a.address)>" } ?? a.address } ?? "?"
                    let date = e.date.map { AgentFormat.when($0) } ?? ""
                    var line = "\(seen ? "" : "● ")uid \(m.uid) · \(date) · \(from) — \(e.subject ?? "(no subject)")"
                    let preview = AgentFormat.snippet(Self.cleanMailText(e.text), width: 110)
                    if !preview.isEmpty { line += "\n    " + preview }
                    out.append(line)
                }
                if shown == 0 { out.append(unreadOnly ? "(no unread in the newest \(span))" : "(empty)") }
            } catch {
                out.append("## account=\(acct.id)  \(acct.address)\nerror: \(error.localizedDescription)")
            }
        }
        return out.isEmpty ? "(no mail accounts set up)" : out.joined(separator: "\n")
    }

    func fetchOne(account: String?, uid: Int?, messageID: String?) async throws -> (AccountConfig, Int, IMAPClient.FetchedMessage) {
        let accounts = try mailAccounts(matching: account)
        guard !accounts.isEmpty else { throw CLIError("no mail account is set up") }
        let mid = messageID?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if let uid, uid > 0, accounts.count > 1, mid.isEmpty {
            throw CLIError("uid is per account; pass account too (the account=… line above it in list_mail): " + accounts.map(\.id).joined(separator: ", "))
        }
        if let uid, uid > 0, accounts.count == 1 {
            let acct = accounts[0]
            let c = try await open(acct)
            let msgs = try await c.fetch(range: String(uid), byUID: true)
            await c.logout()
            guard let m = msgs.first else { throw CLIError("uid \(uid) not found in \(acct.id) (\(acct.address)); run list_mail account=\(acct.id) for current uids") }
            return (acct, uid, m)
        }
        guard !mid.isEmpty else {
            throw CLIError("pass account + uid (from list_mail) or message_id (from search)")
        }
        for acct in accounts {
            guard let c = try? await open(acct) else { continue }
            if let found = try? await c.searchMessageID(mid).max(), let m = try? await c.fetch(range: String(found), byUID: true).first {
                await c.logout()
                return (acct, found, m)
            }
            await c.logout()
        }
        throw CLIError("message_id \(mid) is not in any inbox (it may be archived or in another folder)")
    }

    func readMail(account: String?, uid: Int?, messageID: String?, maxChars: Int = 8000) async throws -> String {
        let (acct, uid, m) = try await fetchOne(account: account, uid: uid, messageID: messageID)
        let e = MIMEParser.parse(m.source)
        var lines = [
            "account=\(acct.id) uid=\(uid)\(m.flags.contains("\\Seen") ? "" : " · unread")",
            "From: \(e.from.map { "\($0.displayName) <\($0.address)>" } ?? "?")",
            "To: \(e.addresses("to").map(\.address).joined(separator: ", "))",
        ]
        let cc = e.addresses("cc").map(\.address)
        if !cc.isEmpty { lines.append("Cc: \(cc.joined(separator: ", "))") }
        lines += ["Subject: \(e.subject ?? "")", "Date: \(e.date.map { AgentFormat.when($0) } ?? e.header("date") ?? "")"]
        if !e.attachments.isEmpty {
            lines.append("Attachments: " + e.attachments.map { "\($0.filename) (\($0.mimeType), \($0.size) B)" }.joined(separator: "; "))
        }
        lines.append("")
        let text = Self.cleanMailText(e.text)
        lines.append(String(text.prefix(maxChars)))
        if text.count > maxChars { lines.append("… (\(text.count - maxChars) more characters cut)") }
        return lines.joined(separator: "\n")
    }

    func search(query: String, source: String?, limit: Int) async throws -> String {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { throw CLIError("query is empty: pass words, a sender name, or an email address") }
        let want = (source ?? "all").lowercased()
        let wantMail = want != "chats" && want != "chat"
        let wantChats = want != "mail" && want != "email"
        let terms = AgentFormat.searchTerms(q)
        var hits: [(Date, String)] = []
        var errors: [String] = []
        do {
            for h in try store().search(q, limit: limit * 3) {
                let m = h.message
                let isMail = h.conversationKind == .email
                if isMail ? !wantMail : !wantChats { continue }
                let who = m.outbound ? "me" : (m.senderName.isEmpty ? m.senderHandle : m.senderName)
                let body = AgentFormat.snippet(m.subject.map { isMail ? "\($0) — \(m.body)" : m.body } ?? m.body, terms: terms, width: 120)
                if isMail {
                    let from = m.outbound ? "me" : (m.senderHandle.contains("@") && !m.senderName.isEmpty && m.senderName != m.senderHandle
                        ? "\(m.senderName) <\(m.senderHandle)>" : who)
                    hits.append((m.sentAt, "mail · \(h.accountLabel) · \(AgentFormat.when(m.sentAt)) · \(from)\n    \(body)\n    → read_mail account=\(m.accountID) message_id=\(m.externalID)"))
                } else {
                    hits.append((m.sentAt, "chat · \(h.conversationTitle) · \(AgentFormat.when(m.sentAt)) · \(who)\n    \(body)\n    → read_chat chat=\(h.conversationExternalID)"))
                }
            }
        } catch { errors.append("(Birdsong store unavailable: \(error.localizedDescription))") }
        if wantChats {
            do {
                let found = try imessage.search(q, limit: limit)
                if !found.isEmpty {
                    let titles = Dictionary((try? imessage.chats(limit: 1000))?.map { ($0.guid, $0.title) } ?? [], uniquingKeysWith: { a, _ in a })
                    for m in found {
                        let title = titles[m.chatGUID] ?? m.chatGUID
                        hits.append((m.date, "chat · [iMessage] \(title) · \(AgentFormat.when(m.date)) · \(m.senderName)\n    \(AgentFormat.snippet(m.text, terms: terms, width: 120))\n    → read_chat chat=\(m.chatGUID)"))
                    }
                }
            } catch { errors.append("(iMessage unavailable: \(error.localizedDescription))") }
        }
        let shown = hits.sorted { $0.0 > $1.0 }.prefix(limit).map(\.1)
        if shown.isEmpty {
            return (["No messages matched \"\(q)\". Search covers mail and chats Birdsong has synced plus iMessage. Try fewer or different words, a first name, or list_chats query=… to match a chat title."] + errors).joined(separator: "\n")
        }
        var out = Array(shown)
        if hits.count > shown.count { out.append("(\(hits.count - shown.count) more; raise limit or add words)") }
        return (out + errors).joined(separator: "\n")
    }
}
