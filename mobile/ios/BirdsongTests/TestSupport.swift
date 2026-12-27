import Foundation
@testable import Birdsong

/// A fixed moment, so demo dates and labels are stable.
let testNow = Date(timeIntervalSince1970: 1_800_000_000)

func makeService(paired: Bool = true) -> DemoBirdsongService {
    DemoBirdsongService(now: testNow, paired: paired, clock: { testNow.addingTimeInterval(60) })
}
