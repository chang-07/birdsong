import SwiftUI

struct QuillMark: View {
    var size: CGFloat

    var body: some View {
        Canvas { ctx, canvasSize in
            let s = canvasSize.width / 640
            ctx.translateBy(x: canvasSize.width / 2 - 506 * s, y: canvasSize.height / 2 - 540 * s)
            ctx.scaleBy(x: s, y: s)
            var feather = Path()
            feather.move(to: CGPoint(x: 318, y: 736))
            feather.addCurve(to: CGPoint(x: 752, y: 272), control1: CGPoint(x: 284, y: 520), control2: CGPoint(x: 470, y: 300))
            feather.addCurve(to: CGPoint(x: 318, y: 736), control1: CGPoint(x: 774, y: 530), control2: CGPoint(x: 566, y: 720))
            feather.closeSubpath()
            ctx.drawLayer { layer in
                layer.fill(feather, with: .color(.primary))
                layer.blendMode = .destinationOut
                let cut = size < 32 ? 1.35 : 1.0
                for (a, b, w) in [((262.0, 800.0), (676.0, 360.0), 20.0), ((500, 556), (760, 640), 22), ((590, 460), (380, 380), 22)] {
                    var line = Path()
                    line.move(to: CGPoint(x: a.0, y: a.1))
                    line.addLine(to: CGPoint(x: b.0, y: b.1))
                    layer.stroke(line, with: .color(.black), style: StrokeStyle(lineWidth: w * cut, lineCap: .round))
                }
            }
            var stem = Path()
            stem.move(to: CGPoint(x: 250, y: 812))
            stem.addLine(to: CGPoint(x: 330, y: 726))
            ctx.stroke(stem, with: .color(.primary), style: StrokeStyle(lineWidth: 26, lineCap: .round))
        }
        .frame(width: size, height: size)
    }
}
