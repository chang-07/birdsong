import Foundation

public struct EmojiMatch: Hashable, Sendable {
    public let emoji: String
    public let name: String
}

public enum EmojiSearch {
    private struct Entry: Sendable {
        let emoji: String
        let name: String
        let words: [String]
    }

    private static let ranges: [ClosedRange<UInt32>] = [
        0x1F300...0x1F5FF, 0x1F600...0x1F64F, 0x1F680...0x1F6FF, 0x1F900...0x1F9FF,
        0x1FA70...0x1FAFF, 0x2600...0x26FF, 0x2700...0x27BF, 0x2300...0x23FF, 0x2B00...0x2BFF,
    ]

    private static let index: [Entry] = {
        var out: [Entry] = []
        var seen = Set<String>()
        for (code, emoji) in MessageText.shortcodes.sorted(by: { $0.key < $1.key }) {
            out.append(Entry(emoji: emoji, name: code, words: code.split(whereSeparator: { $0 == "_" || $0 == "-" }).map(String.init)))
        }
        for range in ranges {
            for v in range {
                guard let scalar = Unicode.Scalar(v), scalar.properties.isEmojiPresentation,
                      let raw = scalar.properties.name else { continue }
                let name = raw.lowercased().replacingOccurrences(of: " ", with: "_")
                let emoji = String(Character(scalar))
                guard seen.insert(name).inserted else { continue }
                out.append(Entry(emoji: emoji, name: name, words: name.split(separator: "_").map(String.init)))
            }
        }
        return out
    }()

    public static func matches(_ query: String, limit: Int = 8) -> [EmojiMatch] {
        let q = query.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: ": "))
        guard q.count >= 2 else { return [] }
        let qWords = q.split(whereSeparator: { $0 == "_" || $0 == " " || $0 == "-" }).map(String.init)
        var scored: [(Int, Int, Entry)] = []
        for (order, e) in index.enumerated() {
            var score: Int?
            if e.name == q { score = 0 }
            else if e.name.hasPrefix(q) { score = 1 }
            else if qWords.allSatisfy({ w in e.words.contains { $0.hasPrefix(w) } }) { score = 2 + e.words.count }
            else if e.name.contains(q) { score = 20 }
            if let score { scored.append((score, order, e)) }
        }
        scored.sort { ($0.0, $0.1) < ($1.0, $1.1) }
        var seen = Set<String>(), out: [EmojiMatch] = []
        for (_, _, e) in scored where seen.insert(e.emoji).inserted {
            out.append(EmojiMatch(emoji: e.emoji, name: e.name))
            if out.count == limit { break }
        }
        return out
    }

    public static func activeToken(in text: String) -> String? {
        guard let colon = text.lastIndex(of: ":") else { return nil }
        let token = text[text.index(after: colon)...]
        guard token.count >= 2, token.allSatisfy({ $0.isLetter || $0.isNumber || $0 == "_" || $0 == "-" || $0 == "+" }) else { return nil }
        if colon != text.startIndex {
            let before = text[text.index(before: colon)]
            guard before.isWhitespace else { return nil }
        }
        return String(token)
    }

    public static func replacingToken(in text: String, with emoji: String) -> String {
        guard let colon = text.lastIndex(of: ":") else { return text }
        return String(text[..<colon]) + emoji + " "
    }

    public static func expandClosedShortcode(_ text: String) -> String? {
        guard text.hasSuffix(":"), text.count > 2 else { return nil }
        let body = text.dropLast()
        guard let open = body.lastIndex(of: ":") else { return nil }
        let name = String(body[body.index(after: open)...]).lowercased()
        guard !name.isEmpty, !name.contains(" ") else { return nil }
        if open != body.startIndex, !body[body.index(before: open)].isWhitespace { return nil }
        let emoji = MessageText.shortcodes[name] ?? matches(name, limit: 1).first(where: { $0.name == name })?.emoji
        guard let emoji else { return nil }
        return String(body[..<open]) + emoji
    }
}

public enum FuzzyMatch {
    public static func score(_ query: String, _ candidate: String) -> Int? {
        let q = Array(query.lowercased().filter { !$0.isWhitespace })
        guard !q.isEmpty else { return 0 }
        let c = Array(candidate.lowercased())
        var qi = 0, score = 0, last = -2, streak = 0
        for (ci, ch) in c.enumerated() where qi < q.count && ch == q[qi] {
            let boundary = ci == 0 || !c[ci - 1].isLetter
            streak = ci == last + 1 ? streak + 1 : 0
            score += 1 + (boundary ? 8 : 0) + streak * 4 - (ci == last + 1 ? 0 : min(ci - last, 6))
            last = ci
            qi += 1
        }
        guard qi == q.count else { return nil }
        if c.starts(with: q) { score += 20 }
        return score
    }
}
