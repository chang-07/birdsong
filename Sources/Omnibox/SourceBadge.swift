import SwiftUI
import OmniboxKit

struct SourceInfo: Hashable {
    let name: String
    let colorHex: String
    let symbol: String
    let title: String

    private static let networks: [(match: String, name: String, color: String, symbol: String)] = [
        ("discord", "Discord", "#5865F2", "gamecontroller.fill"),
        ("instagram", "Instagram", "#E1306C", "camera.fill"),
        ("whatsapp", "WhatsApp", "#25D366", "phone.fill"),
        ("facebook", "Messenger", "#0084FF", "bolt.horizontal.fill"),
        ("messenger", "Messenger", "#0084FF", "bolt.horizontal.fill"),
        ("linkedin", "LinkedIn", "#0A66C2", "briefcase.fill"),
        ("telegram", "Telegram", "#2AABEE", "paperplane.fill"),
        ("signal", "Signal", "#3A76F0", "lock.fill"),
        ("slack", "Slack", "#4A154B", "number"),
        ("twitter", "X", "#1D1D1F", "at"),
        ("imessage", "iMessage", "#34C759", "message.fill"),
        ("sms", "SMS", "#30B94D", "message.fill"),
        ("beeper", "Beeper", "#7B61FF", "bubble.left.and.bubble.right.fill"),
    ]

    static func of(title: String, kind: AccountKind, accountLabel: String, accountColor: String) -> SourceInfo {
        if kind == .email {
            return SourceInfo(name: accountLabel, colorHex: accountColor, symbol: "envelope.fill", title: title)
        }
        let parts = title.components(separatedBy: " · ")
        if parts.count > 1 {
            let prefix = parts[0].lowercased()
            if let n = networks.first(where: { prefix.hasPrefix($0.match) }) {
                return SourceInfo(name: n.name, colorHex: n.color, symbol: n.symbol,
                                  title: parts.dropFirst().joined(separator: " · "))
            }
        }
        return SourceInfo(name: accountLabel, colorHex: accountColor, symbol: "bubble.left.fill", title: title)
    }

    static func network(of item: FeedItem) -> String {
        item.conversation.kind == .email ? "Mail" : of(item).name
    }

    static func color(forNetwork name: String) -> String {
        if name == "Mail" { return "#9B9A97" }
        return networks.first { $0.name == name }?.color ?? "#9B9A97"
    }

    static func of(_ item: FeedItem) -> SourceInfo {
        of(title: item.conversation.title, kind: item.conversation.kind,
           accountLabel: item.accountLabel, accountColor: item.accountColorHex)
    }
}

struct SourceTag: View {
    let info: SourceInfo

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: info.symbol)
                .font(.ui(size: 10, weight: .bold))
                .foregroundStyle(Color(hexString: info.colorHex))
            Text(info.name)
                .font(.ui(size: 12, weight: .medium))
                .foregroundStyle(Theme.textSecondary)
                .lineLimit(1)
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 2)
        .background(
            RoundedRectangle(cornerRadius: 4, style: .continuous)
                .fill(Theme.tint(info.colorHex))
        )
    }
}

struct SourceAvatar: View {
    let name: String
    let handle: String
    let info: SourceInfo
    var size: CGFloat = 36

    var body: some View {
        AvatarView(name: name, handle: handle, size: size)
            .overlay(alignment: .bottomTrailing) {
                let badge = max(13, size * 0.4)
                Circle()
                    .fill(Color(hexString: info.colorHex))
                    .frame(width: badge, height: badge)
                    .overlay(
                        Image(systemName: info.symbol)
                            .font(.ui(size: badge * 0.5, weight: .bold))
                            .foregroundStyle(.white)
                    )
                    .overlay(Circle().stroke(Theme.page, lineWidth: 1.5))
                    .offset(x: 2, y: 2)
            }
    }
}

struct ReplyQuote: View {
    let text: String
    let outbound: Bool

    var body: some View {
        HStack(spacing: 6) {
            RoundedRectangle(cornerRadius: 1)
                .fill(outbound ? Color.white.opacity(0.7) : Theme.textTertiary.opacity(0.5))
                .frame(width: 2)
            Text(text)
                .font(.ui(size: 14.5))
                .foregroundStyle(outbound ? Color.white.opacity(0.85) : Theme.textSecondary)
                .lineLimit(2)
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.vertical, 2)
    }
}

struct SourceSummary: Identifiable, Hashable {
    let name: String
    let colorHex: String
    let unread: Int
    let detail: String?
    var id: String { name }

    static func build(from items: [FeedItem]) -> [SourceSummary] {
        var unread: [String: Int] = [:]
        var mailAccounts = Set<String>()
        for item in items {
            let name = SourceInfo.network(of: item)
            unread[name, default: 0] += item.conversation.archived ? 0 : item.conversation.unreadCount
            if name == "Mail" { mailAccounts.insert(item.conversation.accountID) }
        }
        let order = ["iMessage", "SMS", "Instagram", "Discord", "WhatsApp", "Messenger", "LinkedIn", "Telegram", "Signal", "Slack", "X"]
        let names = unread.keys.sorted { a, b in
            if a == "Mail" { return false }
            if b == "Mail" { return true }
            return (order.firstIndex(of: a) ?? 99, a) < (order.firstIndex(of: b) ?? 99, b)
        }
        return names.map { name in
            SourceSummary(name: name, colorHex: SourceInfo.color(forNetwork: name), unread: unread[name] ?? 0,
                          detail: name == "Mail" ? (mailAccounts.count == 1 ? "1 account" : "\(mailAccounts.count) accounts") : nil)
        }
    }
}

struct MentionText {
    nonisolated(unsafe) private static let regex = try? NSRegularExpression(pattern: "@[\\p{L}][\\p{L}\\p{N}._-]*(?: [\\p{Lu}][\\p{L}]+)?")

    static func attributed(_ text: String) -> AttributedString {
        var out = AttributedString(text)
        guard text.contains("@"), let regex else { return out }
        let ns = text as NSString
        for match in regex.matches(in: text, range: NSRange(location: 0, length: ns.length)) {
            guard let range = Range(match.range, in: text),
                  let lower = AttributedString.Index(range.lowerBound, within: out),
                  let upper = AttributedString.Index(range.upperBound, within: out) else { continue }
            out[lower..<upper].foregroundColor = Theme.accent
            out[lower..<upper].backgroundColor = Theme.accent.opacity(0.12)
        }
        return out
    }
}
