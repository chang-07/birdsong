import Foundation

/// A parsed RFC 5322 message: enough of MIME to render mail in a timeline and
/// thread it correctly. Deliberately a subset — it extracts headers, the best
/// available text body, and attachment metadata.
public struct ParsedEmail: Sendable {
    public var headers: [String: [String]] = [:]
    public var text: String = ""
    public var html: String?
    public var attachments: [Attachment] = []

    public func header(_ name: String) -> String? {
        headers[name.lowercased()]?.last
    }

    public var messageID: String? {
        header("message-id").flatMap { MIMEParser.firstAngleAddress($0) }
    }

    public var references: [String] {
        let combined = (headers["references"] ?? []).joined(separator: " ")
        return MIMEParser.angleAddresses(combined)
    }

    public var inReplyTo: [String] {
        MIMEParser.angleAddresses((headers["in-reply-to"] ?? []).joined(separator: " "))
    }

    public var subject: String? {
        header("subject").map { MIMEParser.decodeEncodedWords($0) }
    }

    public var date: Date? {
        header("date").flatMap { MIMEParser.parseDate($0) }
    }

    public var from: EmailAddress? { addresses("from").first }

    public func addresses(_ headerName: String) -> [EmailAddress] {
        (headers[headerName.lowercased()] ?? []).flatMap { MIMEParser.parseAddressList($0) }
    }
}

public struct EmailAddress: Hashable, Sendable {
    public let name: String?
    public let address: String

    public var displayName: String {
        if let name, !name.isEmpty { return name }
        return address
    }
}

public enum MIMEParser {

    // MARK: - Entry point

    public static func parse(_ data: Data) -> ParsedEmail {
        var email = ParsedEmail()
        let (headerData, bodyData) = splitHeadersAndBody(data)
        email.headers = parseHeaders(headerData)

        let contentType = email.header("content-type") ?? "text/plain"
        let encoding = email.header("content-transfer-encoding") ?? "7bit"
        var attachments: [Attachment] = []
        var html: String?
        email.text = extractText(
            body: bodyData, contentType: contentType, encoding: encoding, attachments: &attachments, html: &html
        )
        email.attachments = attachments
        email.html = html
        return email
    }

    static func splitHeadersAndBody(_ data: Data) -> (Data, Data) {
        // Headers end at the first blank line; tolerate bare LF as well as CRLF.
        if let range = data.range(of: Data("\r\n\r\n".utf8)) {
            return (data[..<range.lowerBound], data[range.upperBound...])
        }
        if let range = data.range(of: Data("\n\n".utf8)) {
            return (data[..<range.lowerBound], data[range.upperBound...])
        }
        return (data, Data())
    }

    static func parseHeaders(_ data: Data) -> [String: [String]] {
        let text = decodeString(data, charset: "utf-8")
        var headers: [String: [String]] = [:]
        var currentName: String?
        var currentValue = ""

        func flush() {
            guard let name = currentName else { return }
            headers[name.lowercased(), default: []].append(
                currentValue.trimmingCharacters(in: .whitespaces)
            )
            currentName = nil
            currentValue = ""
        }

        for rawLine in text.components(separatedBy: "\n") {
            let line = rawLine.hasSuffix("\r") ? String(rawLine.dropLast()) : rawLine
            if line.isEmpty { continue }
            // A leading space or tab continues the previous header (folding).
            if line.first == " " || line.first == "\t" {
                currentValue += " " + line.trimmingCharacters(in: .whitespaces)
                continue
            }
            flush()
            guard let colon = line.firstIndex(of: ":") else { continue }
            currentName = String(line[..<colon]).trimmingCharacters(in: .whitespaces)
            currentValue = String(line[line.index(after: colon)...]).trimmingCharacters(in: .whitespaces)
        }
        flush()
        return headers
    }

    // MARK: - Bodies

    /// Walks the MIME tree and returns the best text representation, collecting
    /// attachment metadata as it goes.
    static func extractText(
        body: Data, contentType: String, encoding: String, attachments: inout [Attachment]
    ) -> String {
        var html: String?
        return extractText(body: body, contentType: contentType, encoding: encoding, attachments: &attachments, html: &html)
    }

    static func extractText(
        body: Data, contentType: String, encoding: String, attachments: inout [Attachment], html: inout String?
    ) -> String {
        let type = contentType.lowercased()

        if type.hasPrefix("multipart/"), let boundary = parameter("boundary", in: contentType), !boundary.isEmpty {
            let parts = splitMultipart(body, boundary: boundary)
            var alternatives: [(type: String, text: String)] = []

            for part in parts {
                let (headerData, partBody) = splitHeadersAndBody(part)
                let headers = parseHeaders(headerData)
                let partType = headers["content-type"]?.last ?? "text/plain"
                let partEncoding = headers["content-transfer-encoding"]?.last ?? "7bit"
                let disposition = headers["content-disposition"]?.last ?? ""

                let filename = parameter("filename", in: disposition)
                    ?? parameter("name", in: partType)

                if disposition.lowercased().hasPrefix("attachment") || filename != nil {
                    attachments.append(Attachment(
                        filename: decodeEncodedWords(filename ?? "attachment"),
                        mimeType: partType.components(separatedBy: ";").first?
                            .trimmingCharacters(in: .whitespaces) ?? "application/octet-stream",
                        size: decodeBody(partBody, encoding: partEncoding).count
                    ))
                    continue
                }

                let text = extractText(
                    body: partBody, contentType: partType, encoding: partEncoding, attachments: &attachments, html: &html
                )
                if !text.isEmpty {
                    alternatives.append((partType.lowercased(), text))
                }
            }

            // Prefer text/plain; fall back to the first thing that produced text.
            if let plain = alternatives.first(where: { $0.type.hasPrefix("text/plain") }) {
                return cleanPlain(plain.text)
            }
            return alternatives.first?.text ?? ""
        }

        let decoded = decodeBody(body, encoding: encoding)
        let charset = parameter("charset", in: contentType) ?? "utf-8"
        let text = decodeString(decoded, charset: charset)

        if type.hasPrefix("text/html") {
            if html == nil { html = text }
            return htmlToText(text)
        }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    static func splitMultipart(_ data: Data, boundary: String) -> [Data] {
        let delimiter = Data("--\(boundary)".utf8)
        var parts: [Data] = []
        var searchStart = data.startIndex
        var partStart: Int?

        while let range = data.range(of: delimiter, in: searchStart..<data.endIndex) {
            if let start = partStart {
                var end = range.lowerBound
                // Trim the CRLF that belongs to the delimiter, not the part.
                if end > start, data[data.index(before: end)] == 0x0A { end = data.index(before: end) }
                if end > start, data[data.index(before: end)] == 0x0D { end = data.index(before: end) }
                parts.append(data[start..<end])
            }
            var next = range.upperBound
            // "--" after the boundary marks the end of the multipart body.
            if next < data.endIndex, data[next] == 0x2D,
               data.index(after: next) < data.endIndex, data[data.index(after: next)] == 0x2D {
                partStart = nil
                break
            }
            while next < data.endIndex, data[next] == 0x0D || data[next] == 0x0A {
                next = data.index(after: next)
            }
            partStart = next
            searchStart = next
        }
        return parts
    }

    static func decodeBody(_ data: Data, encoding: String) -> Data {
        switch encoding.lowercased().trimmingCharacters(in: .whitespaces) {
        case "base64":
            let filtered = data.filter { !($0 == 0x0D || $0 == 0x0A || $0 == 0x20 || $0 == 0x09) }
            return Data(base64Encoded: Data(filtered), options: .ignoreUnknownCharacters) ?? data
        case "quoted-printable":
            return decodeQuotedPrintable(data)
        default:
            return data
        }
    }

    static func decodeQuotedPrintable(_ data: Data) -> Data {
        var output = Data()
        var index = data.startIndex

        func hexValue(_ byte: UInt8) -> UInt8? {
            switch byte {
            case 0x30...0x39: return byte - 0x30
            case 0x41...0x46: return byte - 0x41 + 10
            case 0x61...0x66: return byte - 0x61 + 10
            default: return nil
            }
        }

        while index < data.endIndex {
            let byte = data[index]
            guard byte == 0x3D else { // '='
                output.append(byte)
                index = data.index(after: index)
                continue
            }
            let first = data.index(after: index)
            guard first < data.endIndex else { break }
            // "=\r\n" is a soft line break and disappears.
            if data[first] == 0x0D || data[first] == 0x0A {
                index = data.index(after: first)
                if index < data.endIndex, data[first] == 0x0D, data[index] == 0x0A {
                    index = data.index(after: index)
                }
                continue
            }
            let second = data.index(after: first)
            guard second < data.endIndex,
                  let high = hexValue(data[first]), let low = hexValue(data[second]) else {
                output.append(byte)
                index = data.index(after: index)
                continue
            }
            output.append(high << 4 | low)
            index = data.index(after: second)
        }
        return output
    }

    static func decodeString(_ data: Data, charset: String) -> String {
        let encoding = characterEncoding(for: charset)
        return String(data: data, encoding: encoding)
            ?? String(data: data, encoding: .utf8)
            ?? String(decoding: data, as: UTF8.self)
    }

    static func characterEncoding(for charset: String) -> String.Encoding {
        switch charset.lowercased().trimmingCharacters(in: .whitespaces) {
        case "utf-8", "utf8": return .utf8
        case "us-ascii", "ascii": return .ascii
        case "iso-8859-1", "latin1", "iso8859-1": return .isoLatin1
        case "iso-8859-2": return .isoLatin2
        case "windows-1252", "cp1252": return .windowsCP1252
        case "utf-16": return .utf16
        default: return .utf8
        }
    }

    // MARK: - Header values

    /// Pull `name=value` out of a structured header like Content-Type.
    static func parameter(_ name: String, in header: String) -> String? {
        for component in header.components(separatedBy: ";").dropFirst() {
            let trimmed = component.trimmingCharacters(in: .whitespaces)
            guard let equals = trimmed.firstIndex(of: "=") else { continue }
            let key = String(trimmed[..<equals]).trimmingCharacters(in: .whitespaces).lowercased()
            guard key == name.lowercased() else { continue }
            var value = String(trimmed[trimmed.index(after: equals)...])
                .trimmingCharacters(in: .whitespaces)
            if value.hasPrefix("\""), value.hasSuffix("\""), value.count >= 2 {
                value = String(value.dropFirst().dropLast())
            }
            return value
        }
        return nil
    }

    /// RFC 2047: `=?utf-8?B?...?=` / `=?utf-8?Q?...?=` inside header text.
    public static func decodeEncodedWords(_ input: String) -> String {
        guard input.contains("=?") else { return input }
        var result = ""
        var remainder = Substring(input)

        while let start = remainder.range(of: "=?") {
            result += remainder[..<start.lowerBound]
            let afterStart = remainder[start.upperBound...]
            guard let end = afterStart.range(of: "?=") else {
                result += remainder[start.lowerBound...]
                return result
            }
            let token = afterStart[..<end.lowerBound]
            let pieces = token.components(separatedBy: "?")
            if pieces.count >= 3 {
                let charset = pieces[0]
                let encoding = pieces[1].uppercased()
                let payload = pieces[2...].joined(separator: "?")
                let bytes: Data?
                if encoding == "B" {
                    bytes = Data(base64Encoded: payload, options: .ignoreUnknownCharacters)
                } else {
                    // In Q encoding "_" stands for a space.
                    bytes = decodeQuotedPrintable(Data(payload.replacingOccurrences(of: "_", with: " ").utf8))
                }
                if let bytes {
                    result += decodeString(bytes, charset: charset)
                } else {
                    result += "=?\(token)?="
                }
            } else {
                result += "=?\(token)?="
            }
            remainder = afterStart[end.upperBound...]
        }
        result += remainder
        return result
    }

    /// Split an address-list header, respecting quotes and angle brackets.
    public static func parseAddressList(_ value: String) -> [EmailAddress] {
        var addresses: [EmailAddress] = []
        var current = ""
        var inQuotes = false
        var inAngles = false

        func flush() {
            let trimmed = current.trimmingCharacters(in: .whitespaces)
            current = ""
            guard !trimmed.isEmpty else { return }
            if let address = parseSingleAddress(trimmed) { addresses.append(address) }
        }

        for character in value {
            switch character {
            case "\"": inQuotes.toggle(); current.append(character)
            case "<" where !inQuotes: inAngles = true; current.append(character)
            case ">" where !inQuotes: inAngles = false; current.append(character)
            case "," where !inQuotes && !inAngles: flush()
            default: current.append(character)
            }
        }
        flush()
        return addresses
    }

    static func parseSingleAddress(_ value: String) -> EmailAddress? {
        if let open = value.lastIndex(of: "<"), let close = value.lastIndex(of: ">"), open < close {
            let address = String(value[value.index(after: open)..<close])
                .trimmingCharacters(in: .whitespaces)
            var name = String(value[..<open]).trimmingCharacters(in: .whitespaces)
            if name.hasPrefix("\""), name.hasSuffix("\""), name.count >= 2 {
                name = String(name.dropFirst().dropLast())
            }
            guard !address.isEmpty else { return nil }
            return EmailAddress(name: name.isEmpty ? nil : decodeEncodedWords(name),
                                address: address.lowercased())
        }
        let bare = value.trimmingCharacters(in: .whitespaces)
        guard bare.contains("@") else { return nil }
        return EmailAddress(name: nil, address: bare.lowercased())
    }

    static func firstAngleAddress(_ value: String) -> String? {
        angleAddresses(value).first ?? {
            let trimmed = value.trimmingCharacters(in: .whitespaces)
            return trimmed.isEmpty ? nil : trimmed
        }()
    }

    /// Every `<...>` token in a header, in order — how References is threaded.
    public static func angleAddresses(_ value: String) -> [String] {
        var results: [String] = []
        var current: String?
        for character in value {
            if character == "<" {
                current = ""
            } else if character == ">" {
                if let token = current, !token.isEmpty { results.append("<\(token)>") }
                current = nil
            } else if current != nil {
                current?.append(character)
            }
        }
        return results
    }

    public static func parseDate(_ value: String) -> Date? {
        let cleaned = value.replacingOccurrences(
            of: "\\s*\\([^)]*\\)\\s*$", with: "", options: .regularExpression
        ).trimmingCharacters(in: .whitespaces)

        for format in ["EEE, d MMM yyyy HH:mm:ss Z", "d MMM yyyy HH:mm:ss Z",
                       "EEE, d MMM yyyy HH:mm Z", "d MMM yyyy HH:mm Z"] {
            let formatter = DateFormatter()
            formatter.locale = Locale(identifier: "en_US_POSIX")
            formatter.dateFormat = format
            if let date = formatter.date(from: cleaned) { return date }
        }
        return nil
    }

    public static func cleanPlain(_ text: String) -> String {
        var t = text.replacingOccurrences(of: "\r\n", with: "\n")
        t = t.replacingOccurrences(of: "\\[\\s*([^\\]\\[]*?)\\s*\\]\\(\\s*https?://[^)]{0,800}\\)", with: "$1", options: .regularExpression)
        t = t.replacingOccurrences(of: "\\]\\(\\s*https?://[^)]{0,800}\\)", with: "", options: .regularExpression)
        t = t.replacingOccurrences(of: "\\(\\s*https?://[^)]{30,800}\\)", with: "", options: .regularExpression)
        t = t.replacingOccurrences(of: "(?m)^[ \\t]*[\\[\\]][ \\t]*$", with: "", options: .regularExpression)
        t = t.replacingOccurrences(of: "<https?://[^>\\s]{40,}>", with: "", options: .regularExpression)
        t = t.replacingOccurrences(of: "(?m)^[ \\t]*[-=_*]{8,}[ \\t]*$", with: "", options: .regularExpression)
        t = t.replacingOccurrences(of: "(?m)^[ \\t]+", with: "", options: .regularExpression)
        t = t.replacingOccurrences(of: "[\\u200B-\\u200D\\u2060\\uFEFF\\u034F\\u00AD]", with: "", options: .regularExpression)
        t = t.replacingOccurrences(of: "(?m)^[ \\t]*$\\n", with: "\n", options: .regularExpression)
        t = t.replacingOccurrences(of: "\n{3,}", with: "\n\n", options: .regularExpression)
        return t.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Crude but predictable: strip scripts and tags, unescape the common
    /// entities, collapse the resulting whitespace.
    public static func htmlToText(_ html: String) -> String {
        var text = html
        for pattern in ["<script[^>]*>[\\s\\S]*?</script>", "<style[^>]*>[\\s\\S]*?</style>"] {
            text = text.replacingOccurrences(of: pattern, with: "", options: [.regularExpression, .caseInsensitive])
        }
        text = text.replacingOccurrences(of: "<br\\s*/?>", with: "\n", options: [.regularExpression, .caseInsensitive])
        text = text.replacingOccurrences(of: "</p\\s*>", with: "\n\n", options: [.regularExpression, .caseInsensitive])
        text = text.replacingOccurrences(of: "<[^>]+>", with: "", options: .regularExpression)

        let entities = ["&nbsp;": " ", "&amp;": "&", "&lt;": "<", "&gt;": ">",
                        "&quot;": "\"", "&#39;": "'", "&apos;": "'", "&mdash;": "—", "&ndash;": "–"]
        for (entity, replacement) in entities {
            text = text.replacingOccurrences(of: entity, with: replacement)
        }
        text = text.replacingOccurrences(of: "[ \\t]+", with: " ", options: .regularExpression)
        text = text.replacingOccurrences(of: "\n{3,}", with: "\n\n", options: .regularExpression)
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    // MARK: - Threading

    /// RFC 5322 threading: the root of the References chain identifies the
    /// thread. Falls back to In-Reply-To, then to the message's own id.
    public static func threadKey(for email: ParsedEmail) -> String {
        if let root = email.references.first { return root }
        if let parent = email.inReplyTo.first { return parent }
        if let own = email.messageID { return own }
        return "subject:\(normalizeSubject(email.subject ?? ""))"
    }

    public static func normalizeSubject(_ subject: String) -> String {
        subject.replacingOccurrences(
            of: "^\\s*((re|fwd?|aw|sv|vs)\\s*(\\[\\d+\\])?\\s*:\\s*)+",
            with: "", options: [.regularExpression, .caseInsensitive]
        ).trimmingCharacters(in: .whitespaces)
    }
}
