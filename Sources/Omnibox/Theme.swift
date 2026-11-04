import SwiftUI
import AppKit

/// A Notion-flavoured palette on native macOS chrome.
///
/// Two things carry most of the resemblance: the neutrals are *warm* (Notion's
/// near-black is a brown-grey, not a blue-grey), and selection is a quiet grey
/// fill rather than a saturated accent bar. Accent blue is spent sparingly —
/// on the send button and unread markers, nowhere else.
enum Theme {

    // MARK: - Surfaces

    static let page = dynamic(hex(0xFFFFFF), hex(0x191919))
    static let sidebar = dynamic(hex(0xF7F6F3), hex(0x202020))
    static let list = dynamic(hex(0xFCFCFB), hex(0x1C1C1C))
    static let field = dynamic(hex(0xFFFFFF), hex(0x252525))

    // MARK: - Text

    static let textPrimary = dynamic(hex(0x37352F), white(0.81))
    static let textSecondary = dynamic(hex(0x787774), white(0.55))
    static let textTertiary = dynamic(hex(0x9B9A97), white(0.40))

    // MARK: - Lines and fills

    static let divider = dynamic(warm(0.09), white(0.094))
    static let hover = dynamic(warm(0.045), white(0.055))
    static let selected = dynamic(warm(0.08), white(0.09))
    static let bubbleIncoming = dynamic(hex(0xF1F0EE), hex(0x2C2C2C))

    static let accent = dynamic(hex(0x2383E2), hex(0x2E8FE8))

    /// Outbound bubbles and the send button carry a gradient rather than a
    /// flat fill — the single biggest lever against the app reading as grey.
    static let accentGradient = LinearGradient(
        colors: [Color(hexString: "#2383E2"), Color(hexString: "#2383E2")],
        startPoint: .topLeading, endPoint: .bottomTrailing
    )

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
    static let radius: CGFloat = 5
    static let rowRadius: CGFloat = 4
    static let rowHeight: CGFloat = 28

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

    /// Notion's dividers are the text colour at low alpha, which is what keeps
    /// them warm instead of grey.
    private static func warm(_ alpha: Double) -> NSColor {
        NSColor(srgbRed: 55 / 255, green: 53 / 255, blue: 47 / 255, alpha: alpha)
    }

    private static func white(_ alpha: Double) -> NSColor {
        NSColor(srgbRed: 1, green: 1, blue: 1, alpha: alpha)
    }
}

extension Font {
    /// Notion runs a touch larger than the macOS default; SF at these sizes
    /// keeps the platform feel while matching Notion's rhythm.
    static let omniBody = Font.system(size: 13.5)
    static let omniTitle = Font.system(size: 13.5, weight: .medium)
    static let omniHeading = Font.system(size: 15, weight: .semibold)
    static let omniMeta = Font.system(size: 11.5)
    static let omniLabel = Font.system(size: 11.5, weight: .medium)
    static let omniSidebar = Font.system(size: 13, weight: .medium)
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
                .font(.system(size: 10.5, weight: .medium))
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
