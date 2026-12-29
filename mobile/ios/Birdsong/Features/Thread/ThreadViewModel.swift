import Foundation
import Observation

@MainActor
@Observable
final class ThreadViewModel {
    let service: any BirdsongService
    let conversationID: String
    let pageSize: Int
    private(set) var conversation: Conversation?
    /// Oldest first.
    private(set) var messages: [Message] = []
    private(set) var isLoading = false
    private(set) var isLoadingOlder = false
    private(set) var isSending = false
    var composerText = ""
    var errorMessage: String?
    private var older: PageCursor?

    var canLoadOlder: Bool { older != nil }
    var isEmail: Bool { conversation?.kind == .email }
    var canSend: Bool { !composerText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !isSending }

    init(service: any BirdsongService, conversationID: String, pageSize: Int = 40) {
        self.service = service
        self.conversationID = conversationID
        self.pageSize = pageSize
    }

    func load() async {
        isLoading = true
        defer { isLoading = false }
        do {
            conversation = try await service.conversation(id: conversationID)
            let page = try await service.messages(in: conversationID, before: nil, limit: pageSize)
            messages = page.items
            older = page.next
            if conversation?.isUnread == true {
                try await service.perform(.markRead(conversationID: conversationID))
                conversation?.unreadCount = 0
            }
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func loadOlder() async {
        guard let cursor = older, !isLoadingOlder else { return }
        isLoadingOlder = true
        defer { isLoadingOlder = false }
        do {
            let page = try await service.messages(in: conversationID, before: cursor, limit: pageSize)
            merge(page.items)
            older = page.next
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// Sends the composer text through the Mac. The text stays in the composer if sending fails.
    func send() async {
        let text = composerText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, !isSending else { return }
        isSending = true
        defer { isSending = false }
        let subject = isEmail ? replySubject : nil
        do {
            try await service.perform(.send(conversationID: conversationID, body: text, subject: subject))
            composerText = ""
            let latest = try await service.messages(in: conversationID, before: nil, limit: 5)
            merge(latest.items)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// "Re: <subject of the last email>", without stacking "Re: Re:".
    var replySubject: String {
        let base = messages.last(where: { $0.subject != nil })?.subject ?? conversation?.title ?? ""
        return base.lowercased().hasPrefix("re:") ? base : "Re: \(base)"
    }

    func observe() async {
        for await change in await service.changes() {
            switch change {
            case .reloadAll:
                await refreshLatest()
            case let .threadChanged(id) where id == conversationID:
                await refreshLatest()
            default:
                apply(change)
            }
        }
    }

    /// Loads the newest messages again. Messages still on their way (pending or
    /// failed) are replaced by what the service has now, so a delivered send turns
    /// into the Mac's copy.
    func refreshLatest() async {
        do {
            conversation = try await service.conversation(id: conversationID)
            let page = try await service.messages(in: conversationID, before: nil, limit: pageSize)
            messages.removeAll { $0.delivery != .sent }
            for m in page.items {
                if let i = messages.firstIndex(where: { $0.id == m.id }) { messages[i] = m }
            }
            merge(page.items)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func apply(_ change: Change) {
        switch change {
        case let .messageAdded(m) where m.conversationID == conversationID:
            merge([m])
        case let .messageUpdated(m) where m.conversationID == conversationID:
            if let i = messages.firstIndex(where: { $0.id == m.id }) { messages[i] = m }
        case let .conversationUpdated(c) where c.id == conversationID:
            conversation = c
        default:
            break
        }
    }

    private func merge(_ new: [Message]) {
        let known = Set(messages.map(\.id))
        let fresh = new.filter { !known.contains($0.id) }
        guard !fresh.isEmpty else { return }
        messages = (messages + fresh).sorted { ($0.sentAt, $0.id) < ($1.sentAt, $1.id) }
    }

    /// Messages grouped by calendar day, for the day headers.
    func days(calendar: Calendar = .current) -> [(day: Date, messages: [Message])] {
        var out: [(day: Date, messages: [Message])] = []
        for m in messages {
            let day = calendar.startOfDay(for: m.sentAt)
            if out.last?.day == day { out[out.count - 1].messages.append(m) } else { out.append((day, [m])) }
        }
        return out
    }
}
