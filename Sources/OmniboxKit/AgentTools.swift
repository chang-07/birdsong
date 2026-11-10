import Foundation

public struct ToolArgs {
    public let raw: [String: Any]

    public init(_ raw: [String: Any]) { self.raw = raw }

    private func value(_ keys: [String]) -> Any? {
        for k in keys {
            if let v = raw[k], !(v is NSNull) { return v }
        }
        return nil
    }

    public func string(_ keys: String...) -> String? {
        keys.lazy.compactMap { self.string(single: $0) }.first
    }

    private func string(single key: String) -> String? {
        guard let v = value([key]) else { return nil }
        let s: String
        switch v {
        case let x as String: s = x
        case let x as Int: s = String(x)
        case let x as Double: s = Int(exactly: x).map(String.init) ?? String(x)
        case let x as NSNumber: s = x.stringValue
        default: return nil
        }
        let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
        return t.isEmpty ? nil : t
    }

    public func int(_ keys: String...) -> Int? {
        guard let v = value(keys) else { return nil }
        switch v {
        case let x as Int: return x
        case let x as Double: return Int(exactly: x.rounded(.towardZero))
        case let x as NSNumber: return x.intValue
        case let x as String:
            let t = x.trimmingCharacters(in: .whitespacesAndNewlines)
            return Int(t) ?? Double(t).flatMap { Int(exactly: $0.rounded(.towardZero)) }
        default: return nil
        }
    }

    public func int(_ key: String, default d: Int, range: ClosedRange<Int>) -> Int {
        min(max(int(key) ?? d, range.lowerBound), range.upperBound)
    }

    public func bool(_ keys: String..., default d: Bool = false) -> Bool {
        guard let v = value(keys) else { return d }
        switch v {
        case let x as Bool: return x
        case let x as NSNumber: return x.intValue != 0
        case let x as Int: return x != 0
        case let x as String:
            switch x.trimmingCharacters(in: .whitespaces).lowercased() {
            case "true", "yes", "1", "y", "on": return true
            case "false", "no", "0", "n", "off", "": return false
            default: return d
            }
        default: return d
        }
    }

    public func list(_ keys: String..., split: Bool = true) -> [String] {
        guard let v = value(keys) else { return [] }
        let items: [String]
        switch v {
        case let x as [Any]:
            items = x.compactMap { ($0 as? String) ?? ($0 as? NSNumber)?.stringValue ?? ($0 as? Int).map(String.init) }
        case let x as String:
            items = split ? x.split(whereSeparator: { $0 == "," || $0 == ";" || $0 == "\n" }).map(String.init) : [x]
        default: items = []
        }
        return items.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
    }
}

public struct ChatCandidate: Sendable, Hashable {
    public let id: String
    public let title: String
    public let network: String
    public let lastActivity: Date
    public let unread: Int
    public var aliases: [String]

    public init(id: String, title: String, network: String, lastActivity: Date, unread: Int = 0, aliases: [String] = []) {
        self.id = id
        self.title = title
        self.network = network
        self.lastActivity = lastActivity
        self.unread = unread
        self.aliases = aliases
    }
}

public enum ChatMatch: Sendable, Equatable {
    case found(ChatCandidate, others: [ChatCandidate])
    case ambiguous([ChatCandidate])
    case none(closest: [ChatCandidate])
}

public enum ChatMatcher {
    public static func normalize(_ s: String) -> String {
        let folded = s.folding(options: [.caseInsensitive, .diacriticInsensitive, .widthInsensitive], locale: nil)
        let mapped = folded.map { $0.isLetter || $0.isNumber ? $0 : " " }
        return String(mapped).split(separator: " ").joined(separator: " ")
    }

    public static func score(_ query: String, _ title: String) -> Int {
        let q = normalize(query), t = normalize(title)
        guard !q.isEmpty, !t.isEmpty else { return 0 }
        if t == q { return 100 }
        if !query.contains(where: \.isLetter) {
            let qd = query.filter(\.isNumber), td = title.filter(\.isNumber)
            if qd.count >= 7, td.count >= 7, td.hasSuffix(qd) || qd.hasSuffix(td) { return 90 }
        }
        if t.hasPrefix(q + " ") { return 85 }
        if t.hasPrefix(q) { return 80 }
        let qt = q.split(separator: " ").map(String.init)
        let tt = t.split(separator: " ").map(String.init)
        if qt.allSatisfy(tt.contains) { return 75 }
        if t.contains(q) { return 65 }
        if qt.allSatisfy({ w in tt.contains { $0.hasPrefix(w) } }) { return 55 }
        let fuzzy = qt.allSatisfy { w in
            tt.contains { tok in
                if tok.hasPrefix(w) { return true }
                guard w.count >= 3 else { return false }
                let allowed = w.count >= 6 ? 2 : 1
                return distance(w, tok) <= allowed || distance(w, String(tok.prefix(w.count))) <= allowed
            }
        }
        return fuzzy ? 40 : 0
    }

    static func bestScore(_ query: String, _ c: ChatCandidate) -> Int {
        ([c.title] + c.aliases).map { score(query, $0) }.max() ?? 0
    }

    public static func rank(_ query: String, _ candidates: [ChatCandidate]) -> [(candidate: ChatCandidate, score: Int)] {
        candidates.map { ($0, bestScore(query, $0)) }
            .filter { $0.1 > 0 }
            .sorted { $0.1 != $1.1 ? $0.1 > $1.1 : $0.0.lastActivity > $1.0.lastActivity }
            .map { (candidate: $0.0, score: $0.1) }
    }

    public static func resolve(_ query: String, in candidates: [ChatCandidate], strict: Bool) -> ChatMatch {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        if let exact = candidates.first(where: { $0.id == q }) ?? candidates.first(where: { $0.id.caseInsensitiveCompare(q) == .orderedSame }) {
            return .found(exact, others: [])
        }
        let ranked = rank(q, candidates)
        if strict {
            let exacts = ranked.filter { $0.score == 100 }.map(\.candidate)
            if exacts.count == 1 { return .found(exacts[0], others: []) }
            if exacts.count > 1 { return .ambiguous(Array(exacts.prefix(6))) }
            let strong = ranked.filter { $0.score >= 55 }.map(\.candidate)
            if strong.count == 1 { return .found(strong[0], others: []) }
            if strong.count > 1 { return .ambiguous(Array(strong.prefix(6))) }
            return .none(closest: closest(q, candidates))
        }
        guard let top = ranked.first, top.score >= 40 else { return .none(closest: closest(q, candidates)) }
        let others = ranked.dropFirst().filter { $0.score >= max(40, top.score - 10) }.prefix(4).map(\.candidate)
        return .found(top.candidate, others: Array(others))
    }

    public static func closest(_ query: String, _ candidates: [ChatCandidate], limit: Int = 5) -> [ChatCandidate] {
        let q = normalize(query)
        guard !q.isEmpty else { return Array(candidates.sorted { $0.lastActivity > $1.lastActivity }.prefix(limit)) }
        func similarity(_ c: ChatCandidate) -> Double {
            ([c.title] + c.aliases).map { title -> Double in
                let t = normalize(title)
                let parts = [t] + t.split(separator: " ").map(String.init)
                return parts.map { p in
                    let len = max(p.count, q.count)
                    return len == 0 ? 0 : 1 - Double(distance(q, p)) / Double(len)
                }.max() ?? 0
            }.max() ?? 0
        }
        return candidates.map { ($0, similarity($0)) }
            .sorted { $0.1 != $1.1 ? $0.1 > $1.1 : $0.0.lastActivity > $1.0.lastActivity }
            .prefix(limit).map(\.0)
    }

    static func distance(_ a: String, _ b: String) -> Int {
        let a = Array(a), b = Array(b)
        if a.isEmpty { return b.count }
        if b.isEmpty { return a.count }
        var prev = Array(0...b.count)
        var cur = prev
        for i in 1...a.count {
            cur[0] = i
            for j in 1...b.count {
                cur[j] = min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (a[i - 1] == b[j - 1] ? 0 : 1))
            }
            swap(&prev, &cur)
        }
        return prev[b.count]
    }
}

public enum AgentFormat {
    public static func when(_ date: Date, now: Date = Date(), calendar: Calendar = .current) -> String {
        guard date > .distantPast, date.timeIntervalSince1970 > 0 else { return "?" }
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = calendar.timeZone
        f.dateFormat = "HH:mm"
        let time = f.string(from: date)
        if calendar.isDate(date, inSameDayAs: now) { return "today \(time)" }
        if let y = calendar.date(byAdding: .day, value: -1, to: now), calendar.isDate(date, inSameDayAs: y) { return "yesterday \(time)" }
        if calendar.component(.year, from: date) == calendar.component(.year, from: now) {
            f.dateFormat = "EEE MMM d HH:mm"
        } else {
            f.dateFormat = "yyyy-MM-dd"
        }
        return f.string(from: date)
    }

    public static func oneLine(_ s: String) -> String {
        s.split(whereSeparator: \.isWhitespace).joined(separator: " ")
    }

    public static func snippet(_ text: String, terms: [String] = [], width: Int = 100) -> String {
        let flat = oneLine(text)
        guard flat.count > width else { return flat }
        let lower = flat.lowercased()
        let hit = terms.lazy.compactMap { t -> String.Index? in
            let w = t.lowercased().trimmingCharacters(in: .whitespaces)
            return w.isEmpty ? nil : lower.range(of: w)?.lowerBound
        }.first
        guard let hit else { return String(flat.prefix(width - 1)) + "…" }
        let offset = lower.distance(from: lower.startIndex, to: hit)
        let start = max(0, min(offset - width / 3, flat.count - width))
        let s = flat.index(flat.startIndex, offsetBy: start)
        let e = flat.index(s, offsetBy: width, limitedBy: flat.endIndex) ?? flat.endIndex
        return (start > 0 ? "…" : "") + String(flat[s..<e]) + (e < flat.endIndex ? "…" : "")
    }

    public static func parseISO(_ s: String?) -> Date? {
        guard let s, !s.isEmpty else { return nil }
        let frac = ISO8601DateFormatter()
        frac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return frac.date(from: s) ?? ISO8601DateFormatter().date(from: s)
    }

    public static func describe(_ c: ChatCandidate) -> String {
        "\(c.title) [\(c.network)] id=\(c.id)"
    }

    public static func searchTerms(_ query: String) -> [String] {
        query.split(whereSeparator: \.isWhitespace).map(String.init).filter { !$0.isEmpty }
    }
}
