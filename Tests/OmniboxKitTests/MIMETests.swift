import Testing
import Foundation
@testable import OmniboxKit

@Suite("MIME and email threading")
struct MIMETests {

    @Test("Headers and a plain body are parsed")
    func parsesHeadersAndPlainBody() {
        let raw = """
        From: Dana Whitfield <dana@demo.example>\r
        To: me@x.com, Omar <omar@demo.example>\r
        Subject: Notes from Monday sync\r
        Date: Mon, 21 Jul 2025 09:14:00 -0400\r
        Message-ID: <abc123@demo.example>\r
        Content-Type: text/plain; charset=utf-8\r
        \r
        Recap: search indexing lands this week.\r
        """
        let email = MIMEParser.parse(Data(raw.utf8))

        #expect(email.subject == "Notes from Monday sync")
        #expect(email.messageID == "<abc123@demo.example>")
        #expect(email.from?.address == "dana@demo.example")
        #expect(email.from?.name == "Dana Whitfield")
        #expect(email.addresses("to").map(\.address) == ["me@x.com", "omar@demo.example"])
        #expect(email.text.contains("search indexing"))
        #expect(email.date != nil)
    }

    @Test("Folded headers are unfolded")
    func unfoldsFoldedHeaders() {
        let raw = "Subject: a very long\r\n  folded subject\r\nMessage-ID: <x@y>\r\n\r\nbody"
        #expect(MIMEParser.parse(Data(raw.utf8)).subject == "a very long folded subject")
    }

    @Test("RFC 2047 encoded words are decoded")
    func decodesEncodedWords() {
        #expect(MIMEParser.decodeEncodedWords("=?utf-8?B?SGVsbG8gd29ybGQ=?=") == "Hello world")
        #expect(MIMEParser.decodeEncodedWords("=?utf-8?Q?Caf=C3=A9_time?=") == "Café time")
        #expect(MIMEParser.decodeEncodedWords("plain text") == "plain text")
        #expect(MIMEParser.decodeEncodedWords("Re: =?utf-8?B?SGk=?= there") == "Re: Hi there")
    }

    @Test("Quoted-printable bodies decode, soft breaks disappear")
    func decodesQuotedPrintable() {
        let raw = """
        Message-ID: <qp@x>\r
        Content-Type: text/plain; charset=utf-8\r
        Content-Transfer-Encoding: quoted-printable\r
        \r
        Caf=C3=A9 soft=\r
        wrapped\r
        """
        let email = MIMEParser.parse(Data(raw.utf8))
        #expect(email.text.contains("Café"))
        #expect(email.text.contains("softwrapped"))
    }

    @Test("Base64 bodies decode")
    func decodesBase64() {
        let raw = """
        Message-ID: <b64@x>\r
        Content-Type: text/plain; charset=utf-8\r
        Content-Transfer-Encoding: base64\r
        \r
        SGVsbG8gZnJvbSBiYXNlNjQ=\r
        """
        #expect(MIMEParser.parse(Data(raw.utf8)).text == "Hello from base64")
    }

    @Test("Multipart prefers text/plain and collects attachments")
    func prefersPlainTextPart() {
        let raw = """
        Message-ID: <mp@x>\r
        Content-Type: multipart/mixed; boundary="BOUND"\r
        \r
        --BOUND\r
        Content-Type: text/plain; charset=utf-8\r
        \r
        the plain version\r
        --BOUND\r
        Content-Type: text/html; charset=utf-8\r
        \r
        <p>the <b>html</b> version</p>\r
        --BOUND\r
        Content-Type: application/pdf; name="invoice.pdf"\r
        Content-Disposition: attachment; filename="invoice.pdf"\r
        Content-Transfer-Encoding: base64\r
        \r
        SGVsbG8=\r
        --BOUND--\r
        """
        let email = MIMEParser.parse(Data(raw.utf8))

        #expect(email.text == "the plain version")
        #expect(email.attachments.count == 1)
        #expect(email.attachments.first?.filename == "invoice.pdf")
        #expect(email.attachments.first?.mimeType == "application/pdf")
        #expect(email.attachments.first?.size == 5)
    }

    @Test("HTML-only mail falls back to stripped text")
    func fallsBackToHTML() {
        let raw = """
        Message-ID: <html@x>\r
        Content-Type: multipart/alternative; boundary="B"\r
        \r
        --B\r
        Content-Type: text/html; charset=utf-8\r
        \r
        <style>p{color:red}</style><p>Hello&nbsp;&amp; welcome</p><br><p>Second</p>\r
        --B--\r
        """
        let email = MIMEParser.parse(Data(raw.utf8))
        #expect(email.text.contains("Hello & welcome"))
        #expect(!email.text.contains("<p>"))
        #expect(!email.text.contains("color:red"), "style blocks are dropped, not flattened")
    }

    @Test("Threading follows the References root")
    func threadingFollowsReferences() {
        func email(_ headers: String) -> ParsedEmail {
            MIMEParser.parse(Data((headers + "\r\n\r\nbody").utf8))
        }
        #expect(MIMEParser.threadKey(
            for: email("References: <root@x> <mid@x>\r\nMessage-ID: <leaf@x>")) == "<root@x>")
        #expect(MIMEParser.threadKey(
            for: email("In-Reply-To: <parent@x>\r\nMessage-ID: <leaf@x>")) == "<parent@x>")
        #expect(MIMEParser.threadKey(for: email("Message-ID: <solo@x>")) == "<solo@x>")
    }

    @Test("Reply prefixes are stripped from list titles")
    func normalizesSubjects() {
        #expect(MIMEParser.normalizeSubject("Re: Fwd: Budget") == "Budget")
        #expect(MIMEParser.normalizeSubject("RE[2]: Budget") == "Budget")
        #expect(MIMEParser.normalizeSubject("Budget") == "Budget")
    }

    @Test("Address lists respect commas inside quoted names")
    func addressListParsing() {
        let addresses = MIMEParser.parseAddressList("\"Whitfield, Dana\" <dana@x.com>, omar@y.com")
        #expect(addresses.count == 2)
        #expect(addresses.first?.name == "Whitfield, Dana")
        #expect(addresses.first?.address == "dana@x.com")
        #expect(addresses.last?.address == "omar@y.com")
    }

    @Test("A fetched message converts to the unified shape")
    func convertsFetchedMessage() throws {
        let account = Account(id: "mail", kind: .email, label: "Mail",
                              selfHandle: "me@x.com", colorHex: "#0A84FF")
        let raw = """
        From: Dana <dana@demo.example>\r
        To: me@x.com\r
        Subject: Re: Budget\r
        Message-ID: <m2@demo.example>\r
        References: <m1@demo.example>\r
        Date: Mon, 21 Jul 2025 09:14:00 +0000\r
        \r
        sounds good\r
        """
        let fetched = IMAPClient.FetchedMessage(uid: 12, flags: ["\\Seen"], source: Data(raw.utf8))
        let message = try #require(IMAPConnector.convert(fetched, account: account))

        #expect(message.externalID == "<m2@demo.example>")
        #expect(message.threadKey == "<m1@demo.example>", "replies thread onto the References root")
        #expect(message.threadTitle == "Budget", "the list title drops the Re: prefix")
        #expect(message.subject == "Re: Budget", "the message keeps its real subject")
        #expect(message.read, "the \\Seen flag carries over")
        #expect(!message.outbound)
        #expect(message.participants.sorted() == ["dana@demo.example", "me@x.com"])
    }

    @Test("Outbound mail is detected case-insensitively")
    func detectsOutbound() throws {
        let account = Account(id: "mail", kind: .email, label: "Mail",
                              selfHandle: "Me@X.com", colorHex: "#0A84FF")
        let raw = "From: Me <me@x.com>\r\nTo: dana@y.com\r\nMessage-ID: <o@x>\r\n\r\nsent\r\n"
        let fetched = IMAPClient.FetchedMessage(uid: 1, flags: [], source: Data(raw.utf8))
        let message = try #require(IMAPConnector.convert(fetched, account: account))
        #expect(message.outbound)
    }
}

@Test func plainTextLinkNoiseIsStripped() {
    let raw = "[\n [Wealthsimple]\n\n](https://clicks.example.com/f/a/CAZKKRMsq8NjMompVS_qXQ~~/AAQRxRA~/\nnkTXdunoOlr25Q4kMgQqi8v9ChjeQwgzBywh86Af8GX)\n\n----------------------------\nWe got your deposit!\n\n\n\n\n   Give $25 ( https://clicks.example.com/f/a/k1kVdJ0k83CEWIsnOtrjig~~/AAQRxRA~/vZ5U88 )"
    let clean = MIMEParser.cleanPlain(raw)
    #expect(!clean.contains("https://"))
    #expect(!clean.contains("----"))
    #expect(clean.contains("We got your deposit!"))
    #expect(clean.contains("Give $25"))
    #expect(!clean.contains("\n\n\n"))
}

@Test func htmlAlternativeIsKept() {
    let raw = "Content-Type: multipart/alternative; boundary=b\r\nMessage-ID: <x@y>\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--b\r\nContent-Type: text/html\r\n\r\n<p>hi <b>there</b></p>\r\n--b--\r\n"
    let email = MIMEParser.parse(Data(raw.utf8))
    #expect(email.text == "hi")
    #expect(email.html?.contains("<b>there</b>") == true)
}
