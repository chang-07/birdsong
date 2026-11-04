import XCTest
@testable import OmniboxKit

final class IMessageTests: XCTestCase {
    private func blob(_ text: String) -> Data {
        var d = Data("streamtyped\u{81}\u{e8}\u{03}\u{84}\u{01}@\u{84}\u{84}\u{84}\u{12}NSAttributedString\u{00}\u{84}\u{84}\u{08}NSObject\u{00}\u{85}\u{92}\u{84}\u{84}\u{84}\u{08}NSString".utf8)
        d.append(contentsOf: [0x01, 0x94, 0x84, 0x01, 0x2B])
        let body = Array(text.utf8)
        if body.count < 0x80 { d.append(UInt8(body.count)) }
        else { d.append(0x81); d.append(UInt8(body.count & 0xFF)); d.append(UInt8(body.count >> 8)) }
        d.append(contentsOf: body)
        d.append(contentsOf: [0x86, 0x84])
        return d
    }

    func testDecodesShortAttributedBody() {
        XCTAssertEqual(IMessageReader.decodeAttributedBody(blob("hey there 👋")), "hey there 👋")
    }

    func testDecodesLongAttributedBody() {
        let long = String(repeating: "abcdefghij", count: 30)
        XCTAssertEqual(IMessageReader.decodeAttributedBody(blob(long)), long)
    }

    func testGarbageIsNil() {
        XCTAssertNil(IMessageReader.decodeAttributedBody(Data([1, 2, 3])))
    }

    func testHandleNormalization() {
        XCTAssertEqual(IMessageReader.normalize("+1 (519) 555-0100"), "5195550100")
        XCTAssertEqual(IMessageReader.normalize("Me@Example.com"), "me@example.com")
    }

    func testAppleDateHandlesNanoseconds() {
        let d = IMessageReader.appleDate(815_438_059_979_412_096)
        XCTAssertEqual(Calendar(identifier: .gregorian).component(.year, from: d), 2026)
    }
}

