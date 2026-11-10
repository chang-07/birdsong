import SwiftUI
import Observation

@Observable
final class Zoom: @unchecked Sendable {
    static let shared = Zoom()
    static let steps: [CGFloat] = [0.8, 0.9, 1.0, 1.1, 1.2, 1.35, 1.5, 1.7]

    var factor: CGFloat {
        didSet { UserDefaults.standard.set(Double(factor), forKey: "uiZoom") }
    }

    private init() {
        let saved = UserDefaults.standard.double(forKey: "uiZoom")
        factor = saved > 0 ? CGFloat(saved) : 1.0
    }

    func zoomIn() { factor = Self.steps.first { $0 > factor + 0.001 } ?? factor }
    func zoomOut() { factor = Self.steps.last { $0 < factor - 0.001 } ?? factor }
    func reset() { factor = 1.0 }
}

extension Font {
    static func ui(size: CGFloat, weight: Font.Weight = .regular, design: Font.Design = .default) -> Font {
        .system(size: size * Zoom.shared.factor, weight: weight, design: design)
    }
}


enum Space {
    static var xs: CGFloat { 4 * Zoom.shared.factor }
    static var sm: CGFloat { 10 * Zoom.shared.factor }
    static var md: CGFloat { 14 * Zoom.shared.factor }
    static var lg: CGFloat { 18 * Zoom.shared.factor }
    static var xl: CGFloat { 28 * Zoom.shared.factor }
    static var xxl: CGFloat { 36 * Zoom.shared.factor }
}

struct ShadButtonStyle: ButtonStyle {
    enum Variant { case primary, secondary, outline, ghost, destructive }
    enum Size { case sm, md, icon, iconSm }

    var variant: Variant = .primary
    var size: Size = .md

    func makeBody(configuration: Configuration) -> some View {
        StyledBody(configuration: configuration, variant: variant, size: size)
    }

    struct StyledBody: View {
        let configuration: ButtonStyleConfiguration
        let variant: Variant
        let size: Size
        @State private var hovering = false
        @Environment(\.isEnabled) private var enabled

        var body: some View {
            configuration.label
                .font(.ui(size: 15, weight: .medium))
                .lineLimit(1)
                .foregroundStyle(foreground)
                .padding(.horizontal, horizontal)
                .frame(width: width, height: height)
                .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(background))
                .overlay {
                    if variant == .outline {
                        RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.inputBorder)
                    }
                }
                .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
                .opacity(enabled ? (configuration.isPressed ? 0.85 : 1) : 0.5)
                .onHover { hovering = $0 }
        }

        private var height: CGFloat { baseHeight * Zoom.shared.factor }

        private var baseHeight: CGFloat {
            switch size {
            case .sm, .icon: return 37
            case .md: return 41.5
            case .iconSm: return 32
            }
        }

        private var width: CGFloat? {
            switch size {
            case .icon: return Zoom.shared.factor * 37
            case .iconSm: return Zoom.shared.factor * 32
            default: return nil
            }
        }

        private var horizontal: CGFloat { baseHorizontal * Zoom.shared.factor }

        private var baseHorizontal: CGFloat {
            switch size {
            case .sm: return 14
            case .md: return 18.5
            default: return 0
            }
        }

        private var foreground: Color {
            switch variant {
            case .primary: return Theme.primaryForeground
            case .destructive: return .white
            default: return Theme.textPrimary
            }
        }

        private var background: Color {
            switch variant {
            case .primary: return hovering ? Theme.primary.opacity(0.9) : Theme.primary
            case .secondary: return hovering ? Theme.selected : Theme.muted
            case .outline: return hovering ? Theme.hover : Theme.page
            case .ghost: return hovering ? Theme.hover : .clear
            case .destructive: return hovering ? Theme.destructive.opacity(0.9) : Theme.destructive
            }
        }
    }
}

extension ButtonStyle where Self == ShadButtonStyle {
    static func shad(_ variant: ShadButtonStyle.Variant = .primary, size: ShadButtonStyle.Size = .md) -> ShadButtonStyle {
        ShadButtonStyle(variant: variant, size: size)
    }
}

struct ShadCard<Content: View>: View {
    var padding: CGFloat = Space.lg
    @ViewBuilder var content: () -> Content

    var body: some View {
        content()
            .padding(padding)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Theme.raised))
            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.divider))
            .shadow(color: .black.opacity(0.05), radius: 1, y: 1)
    }
}

struct ShadBadge: View {
    enum Variant { case primary, secondary, outline }
    let text: String
    var variant: Variant = .secondary
    var dot: Color? = nil

    var body: some View {
        HStack(spacing: 5) {
            if let dot { Circle().fill(dot).frame(width: 6, height: 6) }
            Text(text)
                .font(.ui(size: 13, weight: .medium))
                .lineLimit(1)
        }
        .foregroundStyle(variant == .primary ? Theme.primaryForeground : Theme.textPrimary)
        .padding(.horizontal, 8)
        .padding(.vertical, 2)
        .background(RoundedRectangle(cornerRadius: 6, style: .continuous)
            .fill(variant == .primary ? Theme.primary : (variant == .secondary ? Theme.muted : Color.clear)))
        .overlay {
            if variant == .outline {
                RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.divider)
            }
        }
    }
}

struct ShadInputStyle: ViewModifier {
    var focused = false

    func body(content: Content) -> some View {
        content
            .textFieldStyle(.plain)
            .font(.ui(size: 15))
            .padding(.horizontal, Space.md)
            .frame(minHeight: 41.5)
            .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Theme.field))
            .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous)
                .strokeBorder(focused ? Theme.textTertiary : Theme.inputBorder, lineWidth: 1))
    }
}

extension View {
    func shadInput(focused: Bool = false) -> some View { modifier(ShadInputStyle(focused: focused)) }
}

struct ShadSeparator: View {
    var body: some View { Rectangle().fill(Theme.divider).frame(height: 1) }
}

private struct StaticScrollKey: EnvironmentKey { static let defaultValue = false }

extension EnvironmentValues {
    var staticScroll: Bool {
        get { self[StaticScrollKey.self] }
        set { self[StaticScrollKey.self] = newValue }
    }
}

struct OmniScroll<Content: View>: View {
    @Environment(\.staticScroll) private var staticScroll
    @ViewBuilder var content: () -> Content

    var body: some View {
        if staticScroll {
            Color.clear
                .overlay(alignment: .top) { VStack(spacing: 0) { content() }.fixedSize(horizontal: false, vertical: true) }
                .clipped()
        } else {
            ScrollView { content() }
        }
    }
}

struct WindowDragArea: NSViewRepresentable {
    final class DragView: NSView {
        override var mouseDownCanMoveWindow: Bool { true }
        override func mouseDown(with event: NSEvent) {
            if event.clickCount == 2 { window?.performZoom(nil) } else { window?.performDrag(with: event) }
        }
    }

    func makeNSView(context: Context) -> NSView { DragView() }
    func updateNSView(_ nsView: NSView, context: Context) {}
}

private struct HoverCursor: ViewModifier {
    let cursor: NSCursor
    let onChange: (Bool) -> Void
    @State private var pushed = false

    func body(content: Content) -> some View {
        content
            .onHover { inside in
                onChange(inside)
                if inside, !pushed { cursor.push(); pushed = true }
                else if !inside, pushed { NSCursor.pop(); pushed = false }
            }
            .onDisappear {
                if pushed { NSCursor.pop(); pushed = false }
            }
    }
}

extension View {
    func hoverCursor(_ cursor: NSCursor, onChange: @escaping (Bool) -> Void = { _ in }) -> some View {
        modifier(HoverCursor(cursor: cursor, onChange: onChange))
    }
}
