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
                .font(.system(size: 8.5, weight: .bold))
                .foregroundStyle(Color(hexString: info.colorHex))
            Text(info.name)
                .font(.system(size: 10.5, weight: .medium))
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
                            .font(.system(size: badge * 0.5, weight: .bold))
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
                .fill(outbound ? Color.white.opacity(0.7) : Theme.accent)
                .frame(width: 2.5)
            Text(text)
                .font(.system(size: 12))
                .foregroundStyle(outbound ? Color.white.opacity(0.85) : Theme.textSecondary)
                .lineLimit(2)
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.vertical, 2)
    }
}
