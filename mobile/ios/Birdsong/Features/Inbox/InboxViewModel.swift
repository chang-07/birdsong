import Foundation
import Observation

@MainActor
@Observable
final class InboxViewModel {
    let service: any BirdsongService
    let pageSize: Int
    private(set) var filter: ConversationFilter = .inbox
    private(set) var conversations: [Conversation] = []
    private(set) var isLoading = false
    private(set) var isLoadingMore = false
    private(set) var hasLoaded = false
    var errorMessage: String?
    private var next: PageCursor?
    private var generation = 0

    var canLoadMore: Bool { next != nil }

    init(service: any BirdsongService, pageSize: Int = 20) {
        self.service = service
        self.pageSize = pageSize
    }

    func setFilter(_ f: ConversationFilter) async {
        guard f != filter else { return }
        filter = f
        await reload()
    }

    /// Loads the first page again.
    func reload() async {
        generation += 1
        let gen = generation
        isLoading = true
        defer { if gen == generation { isLoading = false } }
        do {
            let page = try await service.conversations(filter, after: nil, limit: pageSize)
            // A newer reload (another filter) started meanwhile: drop this result.
            guard gen == generation else { return }
            conversations = page.items
            next = page.next
            errorMessage = nil
            hasLoaded = true
        } catch {
            guard gen == generation else { return }
            errorMessage = error.localizedDescription
        }
    }

    func loadMore() async {
        guard let cursor = next, !isLoadingMore, !isLoading else { return }
        let gen = generation
        isLoadingMore = true
        defer { isLoadingMore = false }
        do {
            let page = try await service.conversations(filter, after: cursor, limit: pageSize)
            guard gen == generation else { return }
            let known = Set(conversations.map(\.id))
            conversations += page.items.filter { !known.contains($0.id) }
            next = page.next
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// Call when a row appears, to load the next page near the end of the list.
    func rowAppeared(_ c: Conversation) async {
        guard let i = conversations.firstIndex(where: { $0.id == c.id }), i >= conversations.count - 5 else { return }
        await loadMore()
    }

    // MARK: Actions

    func markRead(_ c: Conversation) async { await run(.markRead(conversationID: c.id), c.id) }
    func toggleArchived(_ c: Conversation) async { await run(.setArchived(conversationID: c.id, archived: !c.isArchived), c.id) }
    func toggleMuted(_ c: Conversation) async { await run(.setMuted(conversationID: c.id, muted: !c.isMuted), c.id) }

    private func run(_ command: Command, _ id: String) async {
        do {
            try await service.perform(command)
            // Apply now; the same change also arrives on the stream, and applying twice is harmless.
            apply(.conversationUpdated(try await service.conversation(id: id)))
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    // MARK: Changes

    func observe() async {
        for await change in await service.changes() {
            if case .reloadAll = change { await reload() } else { apply(change) }
        }
    }

    func apply(_ change: Change) {
        switch change {
        case let .conversationUpdated(c):
            conversations.removeAll { $0.id == c.id }
            guard filter.includes(c) else { return }
            // Keep newest first. A conversation older than the loaded pages waits for its page.
            if let i = conversations.firstIndex(where: { $0.lastActivity < c.lastActivity }) {
                conversations.insert(c, at: i)
            } else if next == nil {
                conversations.append(c)
            }
        case let .conversationRemoved(id):
            conversations.removeAll { $0.id == id }
        case let .syncStatus(status) where status.mac == nil:
            conversations = []
            next = nil
        default:
            break
        }
    }
}
