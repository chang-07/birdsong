import Foundation

public enum MessageText {
    public static let replyMarker = "\u{21AA} "

    public static let shortcodes: [String: String] = [
        "sob": "😭", "joy": "😂", "skull": "💀", "fire": "🔥", "heart": "❤️", "red_heart": "❤️",
        "thumbsup": "👍", "+1": "👍", "thumbsdown": "👎", "-1": "👎", "pray": "🙏", "clap": "👏",
        "smile": "😄", "smiley": "😃", "grin": "😁", "laughing": "😆", "rofl": "🤣", "wink": "😉",
        "blush": "😊", "heart_eyes": "😍", "kissing_heart": "😘", "thinking": "🤔", "eyes": "👀",
        "100": "💯", "tada": "🎉", "rocket": "🚀", "sparkles": "✨", "star": "⭐", "ok_hand": "👌",
        "wave": "👋", "muscle": "💪", "raised_hands": "🙌", "facepalm": "🤦", "shrug": "🤷",
        "cry": "😢", "sweat_smile": "😅", "upside_down": "🙃", "neutral_face": "😐", "pensive": "😔",
        "rage": "😡", "angry": "😠", "scream": "😱", "flushed": "😳", "sunglasses": "😎", "nerd": "🤓",
        "smirk": "😏", "unamused": "😒", "relieved": "😌", "sleeping": "😴", "yum": "😋", "salute": "🫡",
        "white_check_mark": "✅", "x": "❌", "warning": "⚠️", "question": "❓", "exclamation": "❗",
        "point_up": "☝️", "point_right": "👉", "point_left": "👈", "handshake": "🤝", "moneybag": "💰",
        "goat": "🐐", "cap": "🧢", "nail_care": "💅", "melting_face": "🫠", "pleading_face": "🥺",
        "hugging": "🤗", "partying_face": "🥳", "zany_face": "🤪", "yawning_face": "🥱", "heart_hands": "🫶",
    ]

    nonisolated(unsafe) private static let shortcodeRegex = try? NSRegularExpression(pattern: #":([a-z0-9_+\-]{1,32}):"#)

    public static func emojify(_ text: String) -> String {
        guard text.contains(":"), let regex = shortcodeRegex else { return text }
        var out = text
        let ns = text as NSString
        for match in regex.matches(in: text, range: NSRange(location: 0, length: ns.length)).reversed() {
            let name = ns.substring(with: match.range(at: 1))
            if let emoji = shortcodes[name], let range = Range(match.range, in: out) {
                out.replaceSubrange(range, with: emoji)
            }
        }
        return out
    }

    public static func plain(_ text: String) -> String {
        let text = emojify(text)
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
