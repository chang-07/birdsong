import SwiftUI

struct AuroraBackground: View {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.staticScroll) private var snapshot

    private struct Blob {
        let color: Color
        let x: (Double, Double, Double)
        let y: (Double, Double, Double)
        let radius: Double
    }

    private var blobs: [Blob] {
        let dark = scheme == .dark
        return [
            Blob(color: dark ? Color(red: 0.32, green: 0.24, blue: 0.95) : Color(red: 0.55, green: 0.50, blue: 1.0),
                 x: (0.30, 0.18, 0.050), y: (0.30, 0.12, 0.070), radius: 0.55),
            Blob(color: dark ? Color(red: 0.62, green: 0.20, blue: 0.85) : Color(red: 0.85, green: 0.55, blue: 1.0),
                 x: (0.72, 0.20, 0.037), y: (0.26, 0.14, 0.061), radius: 0.50),
            Blob(color: dark ? Color(red: 0.05, green: 0.62, blue: 0.70) : Color(red: 0.40, green: 0.85, blue: 0.88),
                 x: (0.55, 0.25, 0.043), y: (0.62, 0.12, 0.029), radius: 0.48),
            Blob(color: dark ? Color(red: 0.95, green: 0.52, blue: 0.22) : Color(red: 1.0, green: 0.75, blue: 0.50),
                 x: (0.20, 0.15, 0.031), y: (0.72, 0.10, 0.053), radius: 0.38),
        ]
    }

    var body: some View {
        if reduceMotion || snapshot {
            canvas(at: 12)
        } else {
            TimelineView(.animation(minimumInterval: 1 / 30)) { timeline in
                canvas(at: timeline.date.timeIntervalSinceReferenceDate)
            }
        }
    }

    private func canvas(at t: Double) -> some View {
        let strength = scheme == .dark ? 0.55 : 0.38
        return Canvas { context, size in
            let span = max(size.width, size.height)
            for (i, blob) in blobs.enumerated() {
                let phase = Double(i) * 1.7
                let cx = (blob.x.0 + blob.x.1 * sin(t * blob.x.2 * 2 * .pi + phase)) * size.width
                let cy = (blob.y.0 + blob.y.1 * cos(t * blob.y.2 * 2 * .pi + phase)) * size.height
                let breathe = 1 + 0.12 * sin(t * 0.09 + phase)
                let r = blob.radius * span * breathe
                let rect = CGRect(x: cx - r, y: cy - r, width: r * 2, height: r * 2)
                context.fill(Path(ellipseIn: rect), with: .radialGradient(
                    Gradient(stops: [
                        .init(color: blob.color.opacity(strength), location: 0),
                        .init(color: blob.color.opacity(strength * 0.35), location: 0.45),
                        .init(color: blob.color.opacity(0), location: 1),
                    ]),
                    center: CGPoint(x: cx, y: cy), startRadius: 0, endRadius: r))
            }
        }
        .blendMode(scheme == .dark ? .plusLighter : .normal)
        .overlay(
            LinearGradient(colors: [Theme.page.opacity(0), Theme.page.opacity(0.35), Theme.page.opacity(0.92)],
                           startPoint: .top, endPoint: .bottom)
        )
        .drawingGroup()
        .allowsHitTesting(false)
        .ignoresSafeArea()
    }
}

struct GlowRing: ViewModifier {
    var cornerRadius: CGFloat
    var active: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.staticScroll) private var snapshot

    private let colors: [Color] = [
        Color(red: 0.42, green: 0.36, blue: 1.0), Color(red: 0.75, green: 0.35, blue: 0.95),
        Color(red: 0.15, green: 0.75, blue: 0.80), Color(red: 1.0, green: 0.62, blue: 0.30),
        Color(red: 0.42, green: 0.36, blue: 1.0),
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
