import SwiftUI

/// The small colored square that names a source, as on the Mac.
struct SourceBadge: View {
    let source: Source
    @ScaledMetric(relativeTo: .caption2) private var size: CGFloat = 16

    var body: some View {
        Text(source.glyph)
            .font(.system(size: size * 0.62, weight: .bold, design: .rounded))
            .foregroundStyle(.white)
            .frame(width: size, height: size)
            .background(Color(hex: source.colorHex), in: RoundedRectangle(cornerRadius: size * 0.28, style: .continuous))
            .accessibilityLabel(source.displayName)
    }
}

/// A round avatar with initials in the person's tint, with the source badge in its corner.
struct AvatarView: View {
    let name: String
    let handle: String
    var source: Source?
    var isGroup = false
    @ScaledMetric(relativeTo: .body) private var size: CGFloat = 44
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        ZStack(alignment: .bottomTrailing) {
            Circle()
                .fill(SenderTint.fill(handle, dark: scheme == .dark))
                .overlay {
                    if isGroup {
                        Image(systemName: "person.2.fill")
                            .font(.system(size: size * 0.36))
                            .foregroundStyle(SenderTint.text(handle, dark: scheme == .dark))
                    } else {
                        Text(Formatting.initials(name))
                            .font(.system(size: size * 0.38, weight: .semibold, design: .rounded))
                            .foregroundStyle(SenderTint.text(handle, dark: scheme == .dark))
                    }
                }
                .frame(width: size, height: size)
            if let source {
                SourceBadge(source: source)
                    .padding(1.5)
                    .background(Palette.page, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    .offset(x: 3, y: 3)
            }
        }
        .accessibilityHidden(true)
    }
}

/// The accent-colored unread count.
struct UnreadBadge: View {
    let count: Int
    @Environment(\.accent) private var accent

    var body: some View {
        Text(Formatting.badge(count))
            .font(.caption2.weight(.bold).monospacedDigit())
            .foregroundStyle(Palette.page)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .frame(minWidth: 20)
            .background(accent.color, in: Capsule())
            .accessibilityLabel("\(count) unread")
    }
}

/// An error line that can be closed.
struct ErrorBanner: View {
    let message: String
    let onDismiss: () -> Void

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Palette.amber)
            Text(message).font(.footnote).foregroundStyle(Palette.text)
            Spacer(minLength: 0)
            Button("Close", systemImage: "xmark", action: onDismiss)
                .labelStyle(.iconOnly)
                .font(.footnote)
                .foregroundStyle(Palette.text3)
        }
        .padding(12)
        .background(Palette.field, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .accessibilityElement(children: .combine)
    }
}

/// The connection dot and word.
struct ConnectionLabel: View {
    let status: SyncStatus

    var color: Color {
        switch status.connection {
        case .connected: Palette.live
        case .connecting: Palette.amber
        case .offline, .notPaired: Palette.text4
        }
    }

    var body: some View {
        HStack(spacing: 6) {
            Circle().fill(color).frame(width: 8, height: 8)
            Text(status.connection.label)
        }
        .accessibilityElement(children: .combine)
    }
}
