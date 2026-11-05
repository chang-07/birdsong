import SwiftUI

struct GlowRing: ViewModifier {
    var cornerRadius: CGFloat
    var active: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.staticScroll) private var snapshot

    private let colors: [Color] = [
        Color(white: 0.95), Color(white: 0.30), Color(white: 0.75), Color(white: 0.22), Color(white: 0.95),
    ]

    func body(content: Content) -> some View {
        content
            .background { animated { ring(angle: $0, glow: true) } }
            .overlay { animated { ring(angle: $0, glow: false) } }
    }

    @ViewBuilder
    private func animated(@ViewBuilder _ draw: @escaping (Double) -> some View) -> some View {
        if reduceMotion || snapshot {
            draw(40)
        } else {
            TimelineView(.animation(minimumInterval: 1 / 30)) { timeline in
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
    func glowRing(cornerRadius: CGFloat, active: Bool = false) -> some View {
        modifier(GlowRing(cornerRadius: cornerRadius, active: active))
    }
}
