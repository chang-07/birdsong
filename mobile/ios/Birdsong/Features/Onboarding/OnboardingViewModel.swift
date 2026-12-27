import Foundation
import Observation

@MainActor
@Observable
final class OnboardingViewModel {
    enum Step: Int, CaseIterable, Sendable {
        case welcome, syncMode, pair
    }

    private let service: any BirdsongService
    var step: Step = .welcome
    var syncMode: SyncMode = .onServer
    var manualCode = ""
    private(set) var isPairing = false
    var errorMessage: String?
    private(set) var pairedMac: PairedMac?
    /// Set after the Mac answered: the code to compare with the Mac's.
    private(set) var confirmation: PairingConfirmation?

    init(service: any BirdsongService) {
        self.service = service
    }

    /// True when the typed text is a whole code, so the Pair button can be on.
    var manualCodeIsComplete: Bool { PairingCode.parse(manualCode) != nil }

    func next() {
        guard let n = Step(rawValue: step.rawValue + 1) else { return }
        step = n
    }

    func back() {
        guard let p = Step(rawValue: step.rawValue - 1) else { return }
        step = p
    }

    /// A QR payload came from the camera. Returns true when the Mac answered and
    /// the confirmation code is ready to compare.
    func scanned(_ payload: String) async -> Bool {
        guard !isPairing, confirmation == nil else { return false }
        return await pair(text: payload)
    }

    func submitManualCode() async -> Bool {
        await pair(text: manualCode)
    }

    private func pair(text: String) async -> Bool {
        guard let code = PairingCode.parse(text) else {
            errorMessage = BirdsongError.invalidPairingCode.errorDescription
            return false
        }
        isPairing = true
        errorMessage = nil
        defer { isPairing = false }
        do {
            confirmation = try await service.pair(code: code, mode: syncMode)
            return true
        } catch {
            errorMessage = error.localizedDescription
            return false
        }
    }

    /// The user compared the codes. Returns true when the pairing is kept.
    func confirm(_ matches: Bool) async -> Bool {
        guard confirmation != nil, !isPairing else { return false }
        isPairing = true
        defer { isPairing = false }
        do {
            pairedMac = try await service.confirmPairing(matches)
            confirmation = nil
            if !matches {
                errorMessage = "Pairing cancelled. On your Mac, remove the new iPhone from Settings › iPhone, then try again."
            }
            return pairedMac != nil
        } catch {
            confirmation = nil
            errorMessage = error.localizedDescription
            return false
        }
    }
}
