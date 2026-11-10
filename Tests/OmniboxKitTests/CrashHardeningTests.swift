import XCTest
@testable import OmniboxKit

final class CrashHardeningTests: XCTestCase {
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

    private func header() -> Data {
        var d = Data("xxNSString".utf8)
        d.append(contentsOf: [0x01, 0x94, 0x84, 0x01, 0x2B])
        return d
    }

    func testEveryTruncationOfAttributedBodyIsSafe() {
        for text in ["hi", String(repeating: "synthetic ", count: 40)] {
            let full = blob(text)
            for n in 0...full.count {
                _ = IMessageReader.decodeAttributedBody(full.prefix(n))
                _ = IMessageReader.decodeAttributedBody(Data(full.prefix(n)))
                _ = IMessageReader.decodeAttributedBody(Data(full.suffix(n)))
            }
        }
    }

    func testAttributedBodyLengthPrefixesPastTheEnd() {
        var short = header(); short.append(0x7F); short.append(contentsOf: Array("abc".utf8))
        XCTAssertNil(IMessageReader.decodeAttributedBody(short))

        var two = header(); two.append(0x81)
        XCTAssertNil(IMessageReader.decodeAttributedBody(two))
        two.append(0xFF)
        XCTAssertNil(IMessageReader.decodeAttributedBody(two))

        var four = header(); four.append(contentsOf: [0x82, 0xFF, 0xFF, 0xFF])
        XCTAssertNil(IMessageReader.decodeAttributedBody(four))
        four.append(0xFF)
        XCTAssertNil(IMessageReader.decodeAttributedBody(four))

        var zero = header(); zero.append(0x00)
        XCTAssertNil(IMessageReader.decodeAttributedBody(zero))

        XCTAssertNil(IMessageReader.decodeAttributedBody(Data("NSString".utf8)))
        XCTAssertNil(IMessageReader.decodeAttributedBody(Data("NSString+".utf8)))
        XCTAssertNil(IMessageReader.decodeAttributedBody(Data()))
    }

    func testAttributedBodyRandomGarbage() {
        var rng = SystemRandomNumberGenerator()
        for _ in 0..<500 {
            var d = Data((0..<Int.random(in: 0...64, using: &rng)).map { _ in UInt8.random(in: 0...255, using: &rng) })
            if Bool.random(using: &rng) { d = header() + d }
            _ = IMessageReader.decodeAttributedBody(d)
        }
    }

    func testAttributedBodyInvalidUTF8StillDecodes() {
        var d = header(); d.append(3); d.append(contentsOf: [0xFF, 0xFE, 0xC3])
        XCTAssertNotNil(IMessageReader.decodeAttributedBody(d))
    }

    func testNegativeIMAPLiteralIsIgnored() {
        XCTAssertNil(IMAPClient.trailingLiteralSize("* 1 FETCH (BODY[] {-5}"))
        XCTAssertNil(IMAPClient.trailingLiteralSize("{}"))
        XCTAssertNil(IMAPClient.trailingLiteralSize("}"))
        XCTAssertEqual(IMAPClient.trailingLiteralSize("x {12+}"), 12)
    }

    func testOutOfRangeNumbersDoNotTrap() {
        XCTAssertNil(ToolArgs(["limit": 1e300]).int("limit"))
        XCTAssertNil(ToolArgs(["limit": "1e300"]).int("limit"))
        XCTAssertNil(ToolArgs(["limit": Double.nan]).int("limit"))
        XCTAssertEqual(ToolArgs(["limit": 12.7]).int("limit"), 12)
        XCTAssertEqual(ToolArgs(["id": 1e300]).string("id"), String(1e300))
        XCTAssertEqual(ToolArgs(["id": Double.infinity]).string("id"), String(Double.infinity))
        XCTAssertEqual(ToolArgs(["id": 42.0]).string("id"), "42")
        XCTAssertEqual(ToolArgs(["limit": 1e300]).int("limit", default: 20, range: 1...50), 20)
    }

    func testStoreRowsAndDatesClampInsteadOfTrapping() {
        XCTAssertEqual(Row(values: ["n": .double(.infinity)]).int("n"), 0)
        XCTAssertEqual(Row(values: ["n": .double(.nan)]).int("n"), 0)
        XCTAssertEqual(Row(values: ["n": .double(3.9)]).int("n"), 3)
        XCTAssertEqual(Date(timeIntervalSince1970: .infinity).millis, 0)
        XCTAssertEqual(Date(timeIntervalSince1970: 1e300).millis, 0)
        XCTAssertEqual(Date(timeIntervalSince1970: 1.5).millis, 1500)
    }

    func testHostileMIMEDoesNotTrap() {
        let empty = Data("Content-Type: multipart/mixed; boundary=\"\"\r\n\r\n--\r\n\r\nx\r\n----\r\n".utf8)
        _ = MIMEParser.parse(empty)
        let truncated = Data("Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--".utf8)
        XCTAssertEqual(MIMEParser.parse(truncated).text, "")
        _ = MIMEParser.decodeQuotedPrintable(Data("=".utf8))
        _ = MIMEParser.decodeQuotedPrintable(Data("=4".utf8))
        _ = MIMEParser.decodeQuotedPrintable(Data("=\r".utf8))
        _ = MIMEParser.decodeEncodedWords("=?")
        _ = MIMEParser.decodeEncodedWords("=??=")
        _ = MIMEParser.decodeEncodedWords("=?utf-8?B?=?=")
        _ = MIMEParser.parseAddressList("<>, \"\", <a@b")
        var rng = SystemRandomNumberGenerator()
        for _ in 0..<300 {
            let bytes = (0..<Int.random(in: 0...200, using: &rng)).map { _ in
                [UInt8(ascii: "-"), UInt8(ascii: "\r"), UInt8(ascii: "\n"), UInt8(ascii: "b"), UInt8(ascii: "="), 0xFF].randomElement(using: &rng)!
            }
            _ = MIMEParser.parse(Data("Content-Type: multipart/mixed; boundary=b\r\n\r\n".utf8) + Data(bytes))
        }
    }

    func testOAuthRedirectParsingOfGarbage() {
        for request in ["", " ", "GET", "GET  HTTP/1.1", "\r\n\r\n", "GET /?code= HTTP/1.1", "GET /%zz HTTP/1.1"] {
            if case .success = LoopbackListener.parse(requestLine: request) { XCTFail(request) }
        }
        if case .success(let code) = LoopbackListener.parse(requestLine: "GET /?code=abc HTTP/1.1\r\n") {
            XCTAssertEqual(code, "abc")
        } else { XCTFail() }
    }

    func testPBKDFAcceptsEmptyInputsAndHugeIterations() {
        XCTAssertEqual(SecretStorage.keyFromPassphrase("", salt: "", iterations: 1).count, 32)
        XCTAssertEqual(SecretStorage.keyFromPassphrase("p", salt: "s", iterations: -1).count, 32)
    }
}
