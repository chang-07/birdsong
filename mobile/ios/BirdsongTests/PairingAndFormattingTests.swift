import XCTest
@testable import Birdsong

final class PairingCodeTests: XCTestCase {
    func testParsesQRPayloadWithMacName() throws {
        let code = try XCTUnwrap(PairingCode.parse("birdsong://pair?v=1&code=K7QM-2XPA-9HFD&mac=Studio%20Mac"))
        XCTAssertEqual(code.value, "K7QM2XPA9HFD")
        XCTAssertEqual(code.macName, "Studio Mac")
        XCTAssertEqual(code.formatted, "K7QM-2XPA-9HFD")
    }

    func testParsesTypedCodeAndFixesLookalikes() throws {
        let code = try XCTUnwrap(PairingCode.parse("  k7qm 2xpa 9hfd "))
        XCTAssertEqual(code.value, "K7QM2XPA9HFD")
        XCTAssertNil(code.macName)
        // O reads as 0, I and L as 1.
        XCTAssertEqual(PairingCode.normalize("OOOO-IIII-LLLL"), "000011111111")
    }

    func testRejectsBadInput() {
        XCTAssertNil(PairingCode.parse(""))
        XCTAssertNil(PairingCode.parse("K7QM-2XPA"))            // too short
        XCTAssertNil(PairingCode.parse("K7QM-2XPA-9HFD-1"))     // too long
        XCTAssertNil(PairingCode.parse("K7QM-2XPA-9HFU"))       // U is not in the alphabet
        XCTAssertNil(PairingCode.parse("https://example.com/pair?code=K7QM2XPA9HFD"))
        XCTAssertNil(PairingCode.parse("birdsong://other?code=K7QM2XPA9HFD"))
        XCTAssertNil(PairingCode.parse("birdsong://pair?mac=Studio"))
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
