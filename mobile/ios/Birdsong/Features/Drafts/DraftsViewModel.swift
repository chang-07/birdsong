import Foundation
import Observation

/// Drafts that the assistant, Claude Code or auto-draft wrote. Nothing is sent until the user approves.
@MainActor
@Observable
final class DraftsViewModel {
    let service: any BirdsongService
    private(set) var drafts: [Draft] = []
    private(set) var isLoading = false
    private(set) var hasLoaded = false
    /// Drafts with a command in flight, so their buttons can be off.
    private(set) var busy: Set<String> = []
    var errorMessage: String?

    init(service: any BirdsongService) {
        self.service = service
    }

    func load() async {
        isLoading = true
        defer { isLoading = false }
        do {
            drafts = try await service.pendingDrafts()
            hasLoaded = true
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// Sends the draft, with `editedBody` in place of its text when the user changed it.
    func approve(_ draft: Draft, editedBody: String? = nil) async {
        let edited = editedBody.flatMap { $0 == draft.body ? nil : $0 }
        await run(draft, .approveDraft(id: draft.id, editedBody: edited))
    }

    func discard(_ draft: Draft) async {
        await run(draft, .discardDraft(id: draft.id))
    }

    private func run(_ draft: Draft, _ command: Command) async {
        guard !busy.contains(draft.id) else { return }
        busy.insert(draft.id)
        defer { busy.remove(draft.id) }
        do {
            try await service.perform(command)
            drafts.removeAll { $0.id == draft.id }
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    func observe() async {
        for await change in await service.changes() {
            switch change {
            case .draftsChanged, .reloadAll: await load()
            default: break
            }
        }
    }
}
