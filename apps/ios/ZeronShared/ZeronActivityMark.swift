// The Zeron mark (crates/ui/assets/icons/zeron-logo.svg): 34 rounded cells on
// an 820×940 viewbox, tinted by `color`.
//
// Shared because the Dynamic Island and the widgets brand with it and the
// extension cannot see the app's views; the default tint is `.primary` for
// that reason.

import SwiftUI

struct ZeronActivityMark: View {
    var color: Color = .primary

    static let viewbox = CGSize(width: 820, height: 940)

    /// (x, y) of each 100×100 rx16 cell, in reading order.
    static let cells: [(CGFloat, CGFloat)] = [
        (480, 0), (720, 0),
        (240, 120),
        (120, 240), (240, 240), (480, 240), (720, 240),
        (0, 360), (120, 360), (240, 360), (360, 360),
        (600, 380),
        (0, 480), (120, 480), (240, 480), (360, 480), (720, 480),
        (0, 600), (120, 600), (240, 600), (360, 600), (480, 600), (600, 600), (720, 600),
        (0, 720), (120, 720), (240, 720), (360, 720), (480, 720), (600, 720),
        (120, 840), (240, 840), (360, 840), (480, 840),
    ]

    var body: some View {
        ZeronActivityMarkShape()
            .fill(color)
            .aspectRatio(Self.viewbox.width / Self.viewbox.height, contentMode: .fit)
    }
}

struct ZeronActivityMarkShape: Shape {
    func path(in rect: CGRect) -> Path {
        var path = Path()
        let box = ZeronActivityMark.viewbox
        let scale = min(rect.width / box.width, rect.height / box.height)
        let dx = rect.minX + (rect.width - box.width * scale) / 2
        let dy = rect.minY + (rect.height - box.height * scale) / 2
        for (x, y) in ZeronActivityMark.cells {
            let cell = CGRect(x: dx + x * scale, y: dy + y * scale,
                              width: 100 * scale, height: 100 * scale)
            path.addRoundedRect(in: cell, cornerSize: CGSize(width: 16 * scale, height: 16 * scale))
        }
        return path
    }
}
