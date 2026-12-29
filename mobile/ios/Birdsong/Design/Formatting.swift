import Foundation

/// Text helpers shared by the screens. Pure functions, so the tests can pin them.
enum Formatting {
    /// "just now", "5 min ago", "2 h ago", "3 d ago": the Mac's `drafts_ui::age`.
    static func age(of date: Date, now: Date) -> String {
        let mins = max(0, Int(now.timeIntervalSince(date))) / 60
        switch mins {
        case 0: return "just now"
        case 1...59: return "\(mins) min ago"
        case 60...1439: return "\(mins / 60) h ago"
        default: return "\(mins / 1440) d ago"
        }
    }

    /// Inbox timestamp: the time today, "Yesterday", the weekday this week, else a short date.
    static func listTimestamp(_ date: Date, now: Date, calendar: Calendar = .current) -> String {
        if calendar.isDate(date, inSameDayAs: now) {
            return date.formatted(date: .omitted, time: .shortened)
        }
        if let y = calendar.date(byAdding: .day, value: -1, to: now), calendar.isDate(date, inSameDayAs: y) {
            return "Yesterday"
        }
        if let days = calendar.dateComponents([.day], from: date, to: now).day, days < 7 {
            return date.formatted(.dateTime.weekday(.wide))
        }
        return date.formatted(.dateTime.month(.abbreviated).day())
    }

    /// The day header between messages.
    static func dayHeader(_ date: Date, now: Date, calendar: Calendar = .current) -> String {
        if calendar.isDate(date, inSameDayAs: now) { return "Today" }
        if let y = calendar.date(byAdding: .day, value: -1, to: now), calendar.isDate(date, inSameDayAs: y) {
            return "Yesterday"
        }
        return date.formatted(.dateTime.weekday(.wide).month(.wide).day())
    }

    /// Up to two initials: "Priya Shah" → "PS", "#design-crit" → "D", "" → "?".
    static func initials(_ name: String) -> String {
        let words = name.split(whereSeparator: { $0.isWhitespace || $0 == "@" || $0 == "." || $0 == "," })
        let pick: (Substring) -> String = { w in w.first(where: { $0.isLetter || $0.isNumber }).map { String($0).uppercased() } ?? "" }
        let picked: String
        switch words.count {
        case 0: picked = ""
        case 1: picked = pick(words[0])
        default: picked = pick(words[0]) + pick(words[1])
        }
        let two = String(picked.prefix(2))
        return two.isEmpty ? "?" : two
    }

    /// "99+" past 99.
    static func badge(_ count: Int) -> String { count > 99 ? "99+" : String(count) }
}
