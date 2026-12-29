import XCTest
@testable import Birdsong

final class PairingCodeTests: XCTestCase {
    func testParsesTheSyncLayerFormat() throws {
        let code = try XCTUnwrap(PairingCode.parse(samplePairingPayload))
        XCTAssertEqual(code.macName, "Studio Mac")
        XCTAssertEqual(code.relayURL, "wss://relay.trybirdsong.org")
        XCTAssertEqual(code.expiresAt, Date(timeIntervalSince1970: 4_102_444_800))
        XCTAssertFalse(code.isExpired(now: testNow))
        XCTAssertEqual(code.payload, samplePairingPayload)
    }

    func testAcceptsTypedVariants() throws {
        // Lower case, spaces, line breaks and dashes, as when the code is typed.
        let body = samplePairingPayload.dropFirst(PairingCode.prefix.count)
        var typed = "  birdsong1:"
        for (i, ch) in body.lowercased().enumerated() {
            typed.append(ch)
            if i % 4 == 3 { typed.append(i % 8 == 7 ? "\n" : "-") }
        }
        let code = try XCTUnwrap(PairingCode.parse(typed))
        XCTAssertEqual(code.payload, samplePairingPayload)
    }

    func testExpiredCode() throws {
        let code = try XCTUnwrap(PairingCode.parse(expiredPairingPayload))
        XCTAssertEqual(code.macName, "Old Mac")
        XCTAssertNil(code.relayURL)
        XCTAssertTrue(code.isExpired(now: testNow))
    }

    func testRejectsBadInput() {
        XCTAssertNil(PairingCode.parse(""))
        XCTAssertNil(PairingCode.parse("K7QM-2XPA-9HFD"))                      // the old placeholder format
        XCTAssertNil(PairingCode.parse("BIRDSONG1:"))                          // nothing after the prefix
        XCTAssertNil(PairingCode.parse("BIRDSONG1:AEAACAQD"))                  // truncated
        XCTAssertNil(PairingCode.parse(samplePairingPayload + "1"))            // 1 is not base32
        XCTAssertNil(PairingCode.parse(String(samplePairingPayload.dropLast(9))))  // cut inside the strings
        XCTAssertNil(PairingCode.parse("BIRDSONG2:" + samplePairingPayload.dropFirst(10)))
        XCTAssertNil(PairingCode.parse("https://example.com/pair?code=K7QM2XPA9HFD"))
    }

    func testConfirmationCodeFormat() {
        XCTAssertEqual(PairingConfirmation(macName: "Mac", code: "042917").formattedCode, "042 917")
        XCTAssertEqual(PairingConfirmation(macName: "Mac", code: "42").formattedCode, "42")
    }
}

final class FormattingTests: XCTestCase {
    func testAgeMatchesTheMac() {
        XCTAssertEqual(Formatting.age(of: testNow.addingTimeInterval(-10), now: testNow), "just now")
        XCTAssertEqual(Formatting.age(of: testNow.addingTimeInterval(-5 * 60), now: testNow), "5 min ago")
        XCTAssertEqual(Formatting.age(of: testNow.addingTimeInterval(-3 * 3600), now: testNow), "3 h ago")
        XCTAssertEqual(Formatting.age(of: testNow.addingTimeInterval(-2 * 86_400), now: testNow), "2 d ago")
        XCTAssertEqual(Formatting.age(of: testNow.addingTimeInterval(60), now: testNow), "just now")
    }

    func testInitials() {
        XCTAssertEqual(Formatting.initials("Priya Shah"), "PS")
        XCTAssertEqual(Formatting.initials("mom"), "M")
        XCTAssertEqual(Formatting.initials("ana.ruiz@example.com"), "AR")
        XCTAssertEqual(Formatting.initials("#design-crit"), "D")
        XCTAssertEqual(Formatting.initials(""), "?")
        XCTAssertEqual(Formatting.initials("!!!"), "?")
    }

    func testBadgeCaps() {
        XCTAssertEqual(Formatting.badge(7), "7")
        XCTAssertEqual(Formatting.badge(100), "99+")
    }

    func testDayHeader() {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(identifier: "UTC")!
        XCTAssertEqual(Formatting.dayHeader(testNow, now: testNow, calendar: cal), "Today")
        XCTAssertEqual(Formatting.dayHeader(testNow.addingTimeInterval(-86_400), now: testNow, calendar: cal), "Yesterday")
    }
}

final class SourceGuessTests: XCTestCase {
    func testGuessesFromLabelAndNetwork() {
        XCTAssertEqual(Source.guess(isEmail: true, label: "WhatsApp"), .mail)
        XCTAssertEqual(Source.guess(isEmail: false, label: "WhatsApp"), .whatsApp)
        XCTAssertEqual(Source.guess(isEmail: false, label: "Beeper · Signal"), .signal)
        XCTAssertEqual(Source.guess(isEmail: false, label: "Beeper"), .beeper)
        XCTAssertEqual(Source.guess(isEmail: false, label: "Google Chat (work)"), .googleChat)
        XCTAssertEqual(Source.guess(isEmail: false, label: "Home server"), .matrix)
        XCTAssertEqual(Source.guess(isEmail: false, label: "x", network: "telegram"), .telegram)
    }
}
