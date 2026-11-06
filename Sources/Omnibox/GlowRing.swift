import SwiftUI

struct GlowRing: ViewModifier {
    var cornerRadius: CGFloat
    var active: Bool
    var aurora = false
    var visible = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.staticScroll) private var snapshot

    private var colors: [Color] {
        aurora
            ? [Color(red: 0.55, green: 0.36, blue: 0.96), Color(red: 0.39, green: 0.40, blue: 0.95),
               Color(red: 0.18, green: 0.83, blue: 0.75), Color(red: 0.96, green: 0.71, blue: 0.27),
               Color(red: 0.55, green: 0.36, blue: 0.96)]
            : [Color(white: 0.95), Color(white: 0.30), Color(white: 0.75), Color(white: 0.22), Color(white: 0.95)]
    }

    func body(content: Content) -> some View {
        content
            .background { animated { ring(angle: $0, glow: true) }.opacity(visible ? 1 : 0) }
            .overlay { animated { ring(angle: $0, glow: false) }.opacity(visible ? 1 : 0) }
            .animation(.easeInOut(duration: 0.35), value: visible)
    }

    @ViewBuilder
    private func animated(@ViewBuilder _ draw: @escaping (Double) -> some View) -> some View {
        if reduceMotion || snapshot {
            draw(40)
        } else {
            TimelineView(.animation(minimumInterval: 1 / 30, paused: !visible)) { timeline in
                draw(timeline.date.timeIntervalSinceReferenceDate * (active ? 90 : 16))
            }
        }
    }

    private func ring(angle: Double, glow: Bool) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        let gradient = AngularGradient(colors: colors, center: .center,
                                       angle: .degrees(angle.truncatingRemainder(dividingBy: 360)))
        return Group {
            if glow {
                shape.strokeBorder(gradient, lineWidth: 8).blur(radius: 22).opacity(active ? 0.8 : 0.5)
            } else {
                shape.strokeBorder(gradient, lineWidth: 1.2).opacity(active ? 0.95 : 0.6)
            }
        }
        .allowsHitTesting(false)
    }
}

extension View {
    func glowRing(cornerRadius: CGFloat, active: Bool = false, aurora: Bool = false, visible: Bool = true) -> some View {
        modifier(GlowRing(cornerRadius: cornerRadius, active: active, aurora: aurora, visible: visible))
    }
}
