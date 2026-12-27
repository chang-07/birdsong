import Foundation
import Observation

@MainActor
@Observable
final class SettingsViewModel {
    let service: any BirdsongService
    private(set) var status: SyncStatus = .unpaired
    private(set) var isChangingMode = false
    private(set) var isUnpairing = false
    var errorMessage: String?

    init(service: any BirdsongService) {
        self.service = service
    }

    func load() async {
        status = await service.syncStatus()
    }

    /// Switches between on-server sync and peer-to-peer. The pairing stays.
    func setMode(_ mode: SyncMode) async {
        guard mode != status.mode, !isChangingMode else { return }
        isChangingMode = true
        defer { isChangingMode = false }
        do {
            try await service.setSyncMode(mode)
            status = await service.syncStatus()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// Sets the relay for on-server sync. An empty text goes back to the Mac's relay.
    func setRelayURL(_ text: String) async {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            try await service.setRelayURL(trimmed.isEmpty ? nil : trimmed)
            status = await service.syncStatus()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// Peer-to-peer: use only direct connections, or let n0's public relays and DNS
    /// discovery help the iPhone find the Mac.
    func setDirectOnly(_ on: Bool) async {
        guard on != status.directOnly else { return }
        do {
            try await service.setDirectOnly(on)
            status = await service.syncStatus()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// Forgets the Mac. The app goes back to onboarding.
    func unpair() async -> Bool {
        isUnpairing = true
        defer { isUnpairing = false }
        do {
            try await service.unpair()
            status = await service.syncStatus()
            return true
        } catch {
            errorMessage = error.localizedDescription
            return false
        }
    }

    func observe() async {
        for await change in await service.changes() {
            if case let .syncStatus(s) = change { status = s }
        }
    }

    static var appVersion: String {
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "0"
        let build = info?["CFBundleVersion"] as? String ?? "0"
        return "\(version) (\(build))"
    }
}
