import SwiftUI

struct MoonriseBackground: View {
    var energy: Double
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.staticScroll) private var snapshot
    @Environment(\.displayScale) private var displayScale
    @State private var sky = MoonriseSky()

    var body: some View {
        Group {
            if reduceMotion || snapshot {
                canvas(time: 14)
            } else {
                TimelineView(.animation(minimumInterval: 1 / 30)) { timeline in
                    canvas(time: timeline.date.timeIntervalSinceReferenceDate)
                }
            }
        }
        .allowsHitTesting(false)
        .ignoresSafeArea()
    }

    private func canvas(time: Double) -> some View {
        let sky = sky, dark = scheme == .dark, energy = energy, scale = displayScale
        return Canvas { ctx, size in
            guard let frame = sky.render(size: size, time: time, energy: energy, dark: dark) else { return }
            let rect = CGRect(x: 0, y: 0, width: frame.cell * CGFloat(frame.cols), height: frame.cell * CGFloat(frame.rows))
            ctx.draw(Image(decorative: frame.image, scale: 1).interpolation(.none), in: rect)
            guard frame.cell * scale >= 4 else { return }
            var grid = Path()
            let hair = 0.5 / scale
            for c in 1..<frame.cols {
                let x = CGFloat(c) * frame.cell - hair
                grid.move(to: CGPoint(x: x, y: 0)); grid.addLine(to: CGPoint(x: x, y: rect.height))
            }
            for r in 1..<frame.rows {
                let y = CGFloat(r) * frame.cell - hair
                grid.move(to: CGPoint(x: 0, y: y)); grid.addLine(to: CGPoint(x: rect.width, y: y))
            }
            ctx.stroke(grid, with: .color(dark ? .black.opacity(0.6) : .white.opacity(0.6)), lineWidth: 1 / scale)
        }
    }
}

final class MoonriseSky: @unchecked Sendable {
    struct Frame {
        let image: CGImage
        let cols: Int
        let rows: Int
        let cell: CGFloat
    }

    private struct Bird {
        var x: Double, y: Double, size: Double, speed: Double, phase: Double, flapRate: Double
        var group: Int
    }

    private static let bayer: [Float] = {
        var b: [[Int]] = [[0, 2], [3, 1]]
        var n = 2
        while n < 8 {
            var next = Array(repeating: Array(repeating: 0, count: n * 2), count: n * 2)
            for y in 0..<(n * 2) { for x in 0..<(n * 2) { next[y][x] = 4 * b[y % n][x % n] + [[0, 2], [3, 1]][y / n][x / n] } }
            b = next; n *= 2
        }
        return b.flatMap { $0 }.map { (Float($0) + 0.5) / 64 }
    }()

    private static let craters: [(Double, Double, Double)] = [
        (-0.3, -0.2, 0.22), (0.25, 0.1, 0.16), (-0.05, 0.4, 0.13), (0.35, -0.35, 0.1), (-0.45, 0.25, 0.09),
    ]

    private var cols = 0, rows = 0
    private var buf: [Float] = []
    private var stars: [Float] = []
    private var starPhase: [Float] = []
    private var pixels: [UInt8] = []
    private var birds: [Bird] = []
    private var nextGroup = 0
    private var bigX: Double?
    private var last: Double?
    private var energy = 0.0

    func render(size: CGSize, time t: Double, energy target: Double, dark: Bool) -> Frame? {
        guard size.width > 10, size.height > 10, size.width.isFinite, size.height.isFinite else { return nil }
        let cell = max(2, size.width / 460)
        let c = Int((size.width / cell).rounded(.up)), r = Int((size.height / cell).rounded(.up))
        if c != cols || r != rows { resize(c, r) }
        let dt = last.map { min(0.05, max(0, t - $0)) } ?? 1.0 / 30
        last = t
        energy += (target - energy) * min(1, dt * 3)
        fillSky(t)
        stepBirds(dt: dt, t: t)
        guard let image = shade(dark: dark) else { return nil }
        return Frame(image: image, cols: cols, rows: rows, cell: cell)
    }

    private func resize(_ c: Int, _ r: Int) {
        cols = c; rows = r
        buf = Array(repeating: 0, count: c * r)
        pixels = Array(repeating: 255, count: c * r * 4)
        stars = Array(repeating: 0, count: c * r)
        starPhase = Array(repeating: 0, count: c * r)
        for y in 0..<r {
            for x in 0..<c {
                let i = y * c + x
                if Self.hash(Double(x), Double(y)) > 0.994 { stars[i] = 1 }
                starPhase[i] = Float(Self.hash(Double(y), Double(x)) * 30)
            }
        }
        birds = []
        bigX = nil
    }

    private static func hash(_ x: Double, _ y: Double) -> Double {
        let h = sin(x * 127.1 + y * 311.7) * 43758.5453
        return h - h.rounded(.down)
    }

    private func fillSky(_ t: Double) {
        let e = energy
        let mx = Double(cols) * 0.74, my = Double(rows) * 0.30, radius = Double(rows) * 0.17 * (1 + e * 0.06)
        let reach = radius * 4
        let starPulse = (0..<8).map { 0.55 + 0.4 * sin(t * 2 + Double($0) * 3.7) }
        buf.withUnsafeMutableBufferPointer { b in
            for y in 0..<rows {
                let dy = Double(y) - my
                let sky = 0.10 * (1 - Double(y) / Double(rows))
                for x in 0..<cols {
                    let i = y * cols + x
                    var v = sky
                    if stars[i] > 0 { v += starPulse[Int(starPhase[i]) & 7] }
                    let dx = Double(x) - mx
                    if abs(dx) < reach, abs(dy) < reach {
                        let d = (dx * dx + dy * dy).squareRoot()
                        if d < radius {
                            var m = 0.95 - 0.35 * pow(d / radius, 3)
                            for (cx, cy, cr) in Self.craters {
                                let qx = dx / radius - cx, qy = dy / radius - cy
                                let q = (qx * qx + qy * qy).squareRoot() / cr
                                if q < 1 { m -= 0.22 * (1 - q * q) }
                            }
                            v = m
                        } else {
                            v += 0.32 * exp(-(d - radius) / (radius * 0.55))
                        }
                    }
                    b[i] = Float(min(1, max(0, v)))
                }
            }
        }
    }

    private func spawnGroup(at start: Double? = nil) {
        let depth = Double.random(in: 0...1)
        let s = 5 + 7 * depth
        let n = Int.random(in: 3...7)
        let y = Double(rows) * (0.08 + Double.random(in: 0...0.62))
        let v = 20 * (0.55 + depth * 0.7) * Double(cols) / 200
        let group = nextGroup
        nextGroup += 1
        for j in 0..<n {
            let side = j == 0 ? 0.0 : Double(j % 2 == 1 ? 1 : -1) * (Double(j) / 2).rounded(.up)
            birds.append(Bird(
                x: (start ?? -s * 3) - abs(side) * s * 2.2,
                y: y + side * s * 1.3 + Double.random(in: -0.5...0.5) * s * 0.6,
                size: s * Double.random(in: 0.9...1.1), speed: v, phase: Double.random(in: 0...(2 * .pi)),
                flapRate: 5.5 + Double.random(in: 0...2) - depth * 1.5, group: group))
        }
    }

    private func stepBirds(dt: Double, t: Double) {
        let e = energy
        if birds.isEmpty { for _ in 0..<3 { spawnGroup(at: Double.random(in: 0...Double(cols))) } }
        let sp = 1 + e * 1.6
        for k in birds.indices {
            birds[k].x += birds[k].speed * dt * sp
            birds[k].y += sin(t * 0.9 + birds[k].phase) * birds[k].size * 0.012
            let b = birds[k]
            cut(cx: b.x, cy: b.y, s: b.size, flap: sin(t * b.flapRate * (1 + e * 0.6) + b.phase))
        }
        let goneGroups = Set(birds.filter { $0.x - $0.size * 4 > Double(cols) }.map(\.group))
        if !goneGroups.isEmpty {
            birds.removeAll { $0.x - $0.size * 4 > Double(cols) }
            for _ in goneGroups { spawnGroup() }
        }
        let want = 3 + Int((e * 3).rounded())
        if Set(birds.map(\.group)).count < want, Double.random(in: 0...1) < dt * 0.6 { spawnGroup() }

        let s = Double(rows) * 0.13
        var x = bigX ?? Double(cols) * 0.3
        x += dt * Double(cols) / 36 * (1 + e * 1.4)
        if x - s * 2 > Double(cols) { x = -s * 2 }
        bigX = x
        cut(cx: x, cy: Double(rows) * (0.30 + 0.05 * sin(t * 0.4)), s: s, flap: sin(t * 2.2 * (1 + e * 0.8)))
    }

    private func cut(cx: Double, cy: Double, s: Double, flap: Double) {
        let x0 = max(0, Int((cx - s - 1).rounded(.down))), x1 = min(cols - 1, Int((cx + s + 1).rounded(.up)))
        let y0 = max(0, Int((cy - s * 0.75).rounded(.down))), y1 = min(rows - 1, Int((cy + s * 0.6).rounded(.up)))
        guard x0 <= x1, y0 <= y1 else { return }
        for y in y0...y1 {
            for x in x0...x1 {
                let dx = Double(x) + 0.5 - cx, dy = Double(y) + 0.5 - cy, u = abs(dx) / s
                var inside = false
                if u <= 1 {
                    let yc = -flap * s * 0.42 * pow(u, 1.3) - (1 - flap * flap) * s * 0.10 * sin(.pi * u) + s * 0.04
                    let th = s * 0.17 * pow(1 - u, 0.6) + 0.55
                    if abs(dy - yc) < th / 2 { inside = true }
                }
                if !inside {
                    let bx = dx / (s * 0.11), by = (dy - s * 0.06) / (s * 0.21)
                    let hx = dx / (s * 0.075), hy = (dy + s * 0.13) / (s * 0.075)
                    inside = bx * bx + by * by < 1 || hx * hx + hy * hy < 1
                }
                if inside { buf[y * cols + x] = -1 }
            }
        }
    }

    private func shade(dark: Bool) -> CGImage? {
        let bg: (Float, Float, Float) = dark ? (6, 6, 8) : (250, 250, 250)
        let ink: (Float, Float, Float) = dark ? (228, 228, 228) : (72, 72, 78)
        let levels: Float = 4
        let bayer = Self.bayer
        buf.withUnsafeBufferPointer { b in
            pixels.withUnsafeMutableBufferPointer { p in
                for y in 0..<rows {
                    for x in 0..<cols {
                        let i = y * cols + x
                        var k: Float = 0
                        let v = b[i]
                        if v > 0 { k = min(levels, (v * levels + bayer[(y & 7) * 8 + (x & 7)]).rounded(.down)) / levels * 0.85 }
                        let o = i * 4
                        p[o] = UInt8(bg.0 + (ink.0 - bg.0) * k)
                        p[o + 1] = UInt8(bg.1 + (ink.1 - bg.1) * k)
                        p[o + 2] = UInt8(bg.2 + (ink.2 - bg.2) * k)
                    }
                }
            }
        }
        guard let provider = CGDataProvider(data: Data(pixels) as CFData) else { return nil }
        return CGImage(width: cols, height: rows, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: cols * 4,
                       space: CGColorSpaceCreateDeviceRGB(),
                       bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                       provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    }
}
