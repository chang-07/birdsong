import SwiftUI
import AppKit

/// A Notion-flavoured palette on native macOS chrome.
///
/// Two things carry most of the resemblance: the neutrals are *warm* (Notion's
/// near-black is a brown-grey, not a blue-grey), and selection is a quiet grey
/// fill rather than a saturated accent bar. Accent blue is spent sparingly —
/// on the send button and unread markers, nowhere else.
enum Theme {

    // MARK: - Surfaces (monochrome)

    static let page = dynamic(hex(0xFFFFFF), hex(0x000000))
    static let sidebar = dynamic(hex(0xF7F7F7), hex(0x0A0A0A))
    static let list = dynamic(hex(0xFBFBFB), hex(0x0A0A0A))
    static let field = dynamic(hex(0xF4F4F4), hex(0x141414))
    static let raised = dynamic(hex(0xFFFFFF), hex(0x0B0B0B))
    static let muted = dynamic(hex(0xF0F0F0), hex(0x1A1A1A))

    // MARK: - Text

    static let textPrimary = dynamic(hex(0x0A0A0A), hex(0xECECEC))
    static let textSecondary = dynamic(hex(0x5C5C5C), hex(0xA3A3A3))
    static let textTertiary = dynamic(hex(0x8A8A8A), hex(0x737373))
    static let textQuaternary = dynamic(hex(0xB0B0B0), hex(0x4D4D4D))

    // MARK: - Lines and fills

    static let divider = dynamic(hex(0xEBEBEB), hex(0x1C1C1C))
    static let inputBorder = dynamic(hex(0xDEDEDE), hex(0x262626))
    static let hover = dynamic(hex(0xF5F5F5), hex(0x111111))
    static let selected = dynamic(hex(0xEDEDED), hex(0x1A1A1A))
    static let hairlineHighlight = dynamic(rgba(0x000000, 0.05), rgba(0xFFFFFF, 0.055))
    static let amber = dynamic(hex(0xB7791F), hex(0xF5B544))
    static let live = dynamic(hex(0x16A34A), hex(0x34D399))
    static let ai = dynamic(hex(0x6D5BD0), hex(0xBBA8FF))
    static let bubbleIncoming = dynamic(hex(0xF0F0F0), hex(0x1A1A1A))
    static let bubbleOutgoing = dynamic(hex(0x0A0A0A), hex(0xF5F5F5))
    static let bubbleOutgoingText = dynamic(hex(0xFFFFFF), hex(0x0A0A0A))

    static let primary = dynamic(hex(0x0A0A0A), hex(0xF5F5F5))
    static let primaryForeground = dynamic(hex(0xFFFFFF), hex(0x000000))
    static let accent = dynamic(hex(0x0A0A0A), hex(0xF5F5F5))
    static let destructive = dynamic(hex(0xDC2626), hex(0xF87171))

    static let accentGradient = LinearGradient(colors: [primary, primary], startPoint: .top, endPoint: .bottom)

    /// A stable per-person hue, used for avatars and sender names alike.
    static func senderHue(for handle: String) -> Double {
        var hash: UInt32 = 2166136261
        for byte in handle.utf8 {
            hash = (hash ^ UInt32(byte)) &* 16777619
        }
        return Double(hash % 360) / 360
    }

    static func senderColor(for handle: String) -> Color {
        Color(hue: senderHue(for: handle), saturation: 0.48, brightness: 0.86)
    }

    /// Soft tag fill behind an account chip, in the account's own colour.
    static func tint(_ hex: String, opacity: Double = 0.14) -> Color {
        Color(hexString: hex).opacity(opacity)
    }

    // MARK: - Metrics

    /// Notion keeps its radii small; anything rounder stops reading as a document.
    static let radius: CGFloat = 6
    static let rowRadius: CGFloat = 5
    static let rowHeight: CGFloat = 32

    // MARK: - Building blocks

    private static func dynamic(_ light: NSColor, _ dark: NSColor) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? dark : light
        })
    }

    private static func hex(_ value: UInt32) -> NSColor {
        NSColor(
            srgbRed: Double((value >> 16) & 0xFF) / 255,
            green: Double((value >> 8) & 0xFF) / 255,
            blue: Double(value & 0xFF) / 255,
            alpha: 1
        )
    }

    private static func rgba(_ value: UInt32, _ alpha: Double) -> NSColor {
        hex(value).withAlphaComponent(alpha)
    }

    private static func white(_ alpha: Double) -> NSColor {
        NSColor(srgbRed: 1, green: 1, blue: 1, alpha: alpha)
    }
}

extension Font {
    /// Notion runs a touch larger than the macOS default; SF at these sizes
    /// keeps the platform feel while matching Notion's rhythm.
    static var omniBody: Font { Font.ui(size: 15) }
    static var omniTitle: Font { Font.ui(size: 15, weight: .medium) }
    static var omniHeading: Font { Font.ui(size: 15, weight: .semibold) }
    static var omniMeta: Font { Font.ui(size: 14) }
    static var omniLabel: Font { Font.ui(size: 13, weight: .medium) }
    static var omniSidebar: Font { Font.ui(size: 15) }
}

extension Color {
    /// Parses "#RRGGBB" from the account configuration.
    init(hexString: String) {
        var value = hexString.trimmingCharacters(in: .whitespaces)
        if value.hasPrefix("#") { value.removeFirst() }
        let number = UInt64(value, radix: 16) ?? 0x2383E2
        self.init(
            .sRGB,
            red: Double((number >> 16) & 0xFF) / 255,
            green: Double((number >> 8) & 0xFF) / 255,
            blue: Double(number & 0xFF) / 255,
            opacity: 1
        )
    }
}

/// A row that fills on hover and stays filled when selected — the interaction
/// Notion uses everywhere, and the main reason its lists feel calm.
struct NotionRow<Content: View>: View {
    var selected: Bool = false
    var padding: EdgeInsets = EdgeInsets(top: 5, leading: 8, bottom: 5, trailing: 8)
    var action: () -> Void
    @ViewBuilder var content: () -> Content

    @State private var hovering = false

    var body: some View {
        content()
            .padding(padding)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: Theme.rowRadius, style: .continuous)
                    .fill(selected ? Theme.selected : (hovering ? Theme.hover : .clear))
            )
            .contentShape(RoundedRectangle(cornerRadius: Theme.rowRadius, style: .continuous))
            .onHover { hovering = $0 }
            .onTapGesture(perform: action)
    }
}

/// The small grey caption above a group of sidebar items.
struct SectionLabel: View {
    let text: String

    init(_ text: String) { self.text = text }

    var body: some View {
        Text(text)
            .font(.omniLabel)
            .foregroundStyle(Theme.textTertiary)
            .padding(.horizontal, 8)
            .padding(.top, 14)
            .padding(.bottom, 4)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A soft pill in the account's colour — Notion's tag treatment, which reads
/// better at this size than an icon would.
struct AccountTag: View {
    let label: String
    let colorHex: String

    var body: some View {
        HStack(spacing: 4) {
            Circle()
                .fill(Color(hexString: colorHex))
                .frame(width: 5, height: 5)
            Text(label)
                .font(.ui(size: 12, weight: .medium))
                .foregroundStyle(Theme.textSecondary)
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 2)
        .background(
            RoundedRectangle(cornerRadius: 3.5, style: .continuous)
                .fill(Theme.tint(colorHex))
        )
    }
}

/// Native window vibrancy under the sidebar, so the app still sits in macOS
/// rather than looking like a web page in a window.
struct VisualEffectBackground: NSViewRepresentable {
    var material: NSVisualEffectView.Material = .sidebar

    func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.material = material
        view.blendingMode = .behindWindow
        view.state = .followsWindowActiveState
        return view
    }

    func updateNSView(_ view: NSVisualEffectView, context: Context) {
        view.material = material
    }
}
