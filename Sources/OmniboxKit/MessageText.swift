import Foundation

public enum MessageText {
    public static let replyMarker = "\u{21AA} "

    public static func plain(_ text: String) -> String {
        guard text.contains("<") || text.contains("&") else { return text }
        var s = text
        s = s.replacingOccurrences(of: #"<br\s*/?>"#, with: "\n", options: [.regularExpression, .caseInsensitive])
        s = s.replacingOccurrences(of: #"</p>\s*"#, with: "\n", options: [.regularExpression, .caseInsensitive])
        s = s.replacingOccurrences(of: #"<mx-reply>[\s\S]*?</mx-reply>"#, with: "", options: [.regularExpression, .caseInsensitive])
        s = s.replacingOccurrences(of: #"</?[a-zA-Z][^>]*>"#, with: "", options: .regularExpression)
        for (k, v) in ["&nbsp;": " ", "&lt;": "<", "&gt;": ">", "&quot;": "\"", "&#39;": "'", "&apos;": "'", "&zwnj;": "", "&amp;": "&"] {
            s = s.replacingOccurrences(of: k, with: v)
        }
        return s.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    public static func withReply(_ body: String, quoting sender: String, _ quoted: String) -> String {
        let snippet = plain(quoted).replacingOccurrences(of: "\n", with: " ")
        let short = snippet.count > 90 ? String(snippet.prefix(90)) + "…" : snippet
        return "\(replyMarker)\(sender): \(short)\n\(body)"
    }

    public static func splitReply(_ body: String) -> (quote: String?, text: String) {
        guard body.hasPrefix(replyMarker), let nl = body.firstIndex(of: "\n") else { return (nil, body) }
        let quote = String(body[body.index(body.startIndex, offsetBy: replyMarker.count)..<nl])
        return (quote, String(body[body.index(after: nl)...]))
    }
}
