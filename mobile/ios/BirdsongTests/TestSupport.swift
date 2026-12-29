import Foundation
@testable import Birdsong

/// A fixed moment, so demo dates and labels are stable.
let testNow = Date(timeIntervalSince1970: 1_800_000_000)

func makeService(paired: Bool = true) -> DemoBirdsongService {
    DemoBirdsongService(now: testNow, paired: paired, clock: { testNow.addingTimeInterval(60) })
}

/// A pairing code in the format of `crates/sync` (made with made-up keys): Mac
/// "Studio Mac", relay wss://relay.trybirdsong.org, expires in 2100.
/// crates/mobile/src/sync_tests.rs decodes the same text with the Rust decoder.
let samplePairingPayload = "BIRDSONG1:AEAACAQDAQCQMBYIBEFAWDANBYHQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWAAAAAAPJBSXAAABW53TOM5C6L3SMVWGC6JOORZHSYTJOJSHG33OM4XG64THAAAAACSTOR2WI2LPEBGWCYY"

/// The same format: Mac "Old Mac", no relay, expired in 2001.
let expiredPairingPayload = "BIRDSONG1:AEAACAQDAQCQMBYIBEFAWDANBYHQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBEFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWCYLBMFQWAAAAAADXGWKAAAAAAAAAADU63DEEBGWCYY"
