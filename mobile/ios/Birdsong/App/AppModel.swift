import Foundation
import Observation

/// App-wide state: the pairing and connection status, and the drafts count for the tab badge.
@MainActor
@Observable
final class AppModel {
    let service: any BirdsongService
    private(set) var syncStatus: SyncStatus = .unpaired
    private(set) var draftCount = 0
    /// False until the first status read, so the app does not flash the onboarding screen.
    private(set) var isLoaded = false

    var isPaired: Bool { syncStatus.mac != nil }

    init(service: any BirdsongService) {
        self.service = service
    }

    func load() async {
        syncStatus = await service.syncStatus()
        draftCount = (try? await service.pendingDrafts().count) ?? 0
        isLoaded = true
    }

    /// Applies changes until the calling task is cancelled.
    func observe() async {
        for await change in await service.changes() {
            apply(change)
        }
    }

    func apply(_ change: Change) {
        switch change {
        case let .syncStatus(status):
            let wasPaired = isPaired
            syncStatus = status
            if !wasPaired, isPaired {
                Task { draftCount = (try? await service.pendingDrafts().count) ?? 0 }
            }
        case let .draftsChanged(count):
            draftCount = count
        case .reloadAll:
            Task { draftCount = (try? await service.pendingDrafts().count) ?? 0 }
        default:
            break
        }
    }

    /// Reads the status again, for example right after pairing.
    func refreshStatus() async {
        syncStatus = await service.syncStatus()
        if isPaired { draftCount = (try? await service.pendingDrafts().count) ?? 0 }
    }
}
