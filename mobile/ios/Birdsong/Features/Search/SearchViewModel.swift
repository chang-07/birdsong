import Foundation
import Observation

@MainActor
@Observable
final class SearchViewModel {
    let service: any BirdsongService
    var query = ""
    private(set) var hits: [SearchHit] = []
    private(set) var isSearching = false
    /// The query the current `hits` belong to.
    private(set) var searchedQuery = ""
    var errorMessage: String?

    init(service: any BirdsongService) {
        self.service = service
    }

    /// Conversations whose title or people matched.
    var conversationHits: [SearchHit] { hits.filter { $0.message == nil } }
    /// Messages whose text matched.
    var messageHits: [SearchHit] { hits.filter { $0.message != nil } }

    /// Waits `debounce`, then searches. Call from `.task(id: query)`: a new query cancels the old wait.
    func search(debounce: Duration = .milliseconds(250)) async {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else {
            hits = []
            searchedQuery = ""
            return
        }
        if debounce > .zero {
            do { try await Task.sleep(for: debounce) } catch { return }
        }
        isSearching = true
        defer { isSearching = false }
        do {
            let result = try await service.search(q, limit: 50)
            guard !Task.isCancelled else { return }
            hits = result
            searchedQuery = q
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}
