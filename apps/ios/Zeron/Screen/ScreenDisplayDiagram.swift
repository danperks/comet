// A display prompt card's picture of what its choice does: a monitor, this
// device, and the desktop on each, looping. `ScreenDisplayDiagramScene` says
// where everything is; this paints it, in one canvas, and nothing else in the
// card is redrawn for a frame.

import SwiftUI

struct ScreenDisplayDiagram: View {
    var choice: ScreenDisplayChoice
    /// This device's view, width over height: the shape of the phone drawn.
    var viewerAspect: CGFloat
    /// Looping. Off (the prompt is out of sight), it holds where it is.
    var running: Bool

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Group {
            if reduceMotion {
                picture(at: nil)
            } else {
                TimelineView(.animation(minimumInterval: 1.0 / 30, paused: !running)) { timeline in
                    picture(at: ScreenDisplayDiagramScene.progress(
                        at: timeline.date.timeIntervalSinceReferenceDate
                    ))
                }
            }
        }
        // The card's label says what the picture shows.
        .accessibilityHidden(true)
    }

    private func picture(at progress: Double?) -> some View {
        Canvas { context, size in
            let scene = ScreenDisplayDiagramScene(choice, in: size, viewerAspect: viewerAspect, at: progress)
            Self.paint(scene, in: &context)
        }
    }

    // A picture of a Mac's desktop, so its own colours rather than the
    // app's: lit violet, white windows, and black where a screen shows
    // nothing. Only the hardware around it follows the theme.
    private static let dark = Color(Palette.dynamic(0x27272C, 0x000000))
    private static let wallpaper = Color(Palette.accent).opacity(0.6)
    private static let furniture = Color.white.opacity(0.4)
    private static let windowFill = Color.white.opacity(0.92)
    private static let titleBar = Color.black.opacity(0.2)
    private static let hardware = Color(Palette.tertiary)

    private static func paint(_ scene: ScreenDisplayDiagramScene, in context: inout GraphicsContext) {
        // Everything is sized off the monitor, so a bigger card is the same picture.
        let unit = scene.monitor.height
        let line = max(1, unit * 0.04)
        let monitor = Path(roundedRect: scene.monitor, cornerRadius: unit * 0.07)
        let phone = Path(
            roundedRect: scene.phone,
            cornerRadius: min(scene.phone.width, scene.phone.height) * 0.14
        )

        context.fill(phone, with: .color(dark))
        // On the phone it is cut to the phone's corners. On its way there
        // (a new display), to its own, and the monitor is painted over it.
        let arriving = scene.phoneDesktop.frame
        let onPhone = scene.phone.insetBy(dx: -0.5, dy: -0.5).contains(arriving)
        paint(
            scene.phoneDesktop,
            clippedTo: onPhone ? phone : Path(
                roundedRect: arriving,
                cornerRadius: min(arriving.width, arriving.height) * 0.14
            ),
            unit: unit,
            in: context
        )

        context.fill(Path(scene.neck), with: .color(hardware))
        context.fill(
            Path(roundedRect: scene.foot, cornerRadius: scene.foot.height / 2),
            with: .color(hardware)
        )
        context.fill(monitor, with: .color(dark))
        paint(scene.monitorDesktop, clippedTo: monitor, unit: unit, in: context)

        // The bezels, around the screens rather than over them.
        for screen in [scene.monitor, scene.phone] {
            let radius = screen == scene.monitor
                ? unit * 0.07
                : min(screen.width, screen.height) * 0.14
            context.stroke(
                Path(
                    roundedRect: screen.insetBy(dx: -line / 2, dy: -line / 2),
                    cornerRadius: radius + line / 2
                ),
                with: .color(hardware),
                lineWidth: line
            )
        }
    }

    /// A desktop: wallpaper, a menu bar along the top, a Dock at the bottom
    /// and its windows.
    private static func paint(
        _ desktop: ScreenDisplayDiagramScene.Desktop,
        clippedTo clip: Path,
        unit: CGFloat,
        in context: GraphicsContext
    ) {
        guard desktop.opacity > 0 else { return }
        var context = context
        context.clip(to: clip)
        context.opacity = desktop.opacity
        let frame = desktop.frame
        let scale = desktop.scale
        context.fill(Path(frame), with: .color(wallpaper))
        context.fill(
            Path(CGRect(x: frame.minX, y: frame.minY, width: frame.width, height: unit * 0.085 * scale)),
            with: .color(furniture)
        )
        let dock = CGSize(width: min(frame.width * 0.8, unit * 0.6 * scale), height: unit * 0.1 * scale)
        context.fill(
            Path(
                roundedRect: CGRect(
                    x: frame.midX - dock.width / 2,
                    y: frame.maxY - dock.height - unit * 0.035 * scale,
                    width: dock.width, height: dock.height
                ),
                cornerRadius: dock.height * 0.4
            ),
            with: .color(furniture)
        )
        for window in desktop.windows {
            let radius = unit * 0.045 * scale
            context.fill(Path(roundedRect: window, cornerRadius: radius), with: .color(windowFill))
            context.fill(
                Path(
                    roundedRect: CGRect(
                        x: window.minX, y: window.minY,
                        width: window.width, height: min(window.height, unit * 0.09 * scale)
                    ),
                    cornerRadii: RectangleCornerRadii(topLeading: radius, topTrailing: radius)
                ),
                with: .color(titleBar)
            )
        }
    }
}

#Preview("Diagrams") {
    HStack(spacing: 12) {
        ForEach(ScreenDisplayChoice.allCases, id: \.self) { choice in
            ScreenDisplayDiagram(choice: choice, viewerAspect: 466.0 / 678, running: true)
                .frame(width: 150, height: 88)
        }
    }
    .padding()
    .background(Color(Palette.elevated))
}
