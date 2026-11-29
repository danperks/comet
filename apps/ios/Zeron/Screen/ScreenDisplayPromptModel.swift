// The display prompt's sums: which choices it offers and in what order, how
// wide its cards are, and where everything in a card's diagram is at each
// moment of its loop. Plain values and geometry, so it is unit-tested;
// `ScreenDisplayPrompt` lays out and `ScreenDisplayDiagram` paints.

import CoreGraphics

/// The choices a prompt offers: the ones its host can do.
struct ScreenDisplayOffer: Equatable {
    /// In the enum's order, whatever order they were passed in, each once.
    let choices: [ScreenDisplayChoice]

    init(_ choices: [ScreenDisplayChoice]) {
        self.choices = ScreenDisplayChoice.allCases.filter(choices.contains)
    }

    /// The highlighted card: the one the user tapped, while it is still
    /// offered, and the first until they tap one. Nil with nothing on offer.
    func selection(picked: ScreenDisplayChoice?) -> ScreenDisplayChoice? {
        if let picked, choices.contains(picked) { return picked }
        return choices.first
    }
}

/// The prompt's widths in a container `width` wide. The tight one is an
/// iPhone Duo's outer screen, whose safe area leaves about 382 points.
struct ScreenDisplayPromptLayout: Equatable {
    /// Between the panel and its container.
    static let margin: CGFloat = 10
    /// Inside the panel, around everything.
    static let padding: CGFloat = 12
    /// Between two cards.
    static let spacing: CGFloat = 6
    /// Inside a card, around its diagram and text.
    static let cardPadding: CGFloat = 8
    /// The narrowest a card's two lines of text still read at, and the widest
    /// a card is any use: both at the default text size, and grown with it.
    static let minimumCard: CGFloat = 96
    static let maximumCard: CGFloat = 176
    /// The panel is never narrower than its toggle and buttons need, where
    /// the container has the room.
    static let minimumPanel: CGFloat = 300

    var panelWidth: CGFloat
    var cardWidth: CGFloat
    /// The cards don't fit side by side: the row scrolls sideways, a card at
    /// a time.
    var scrolls: Bool

    init(width: CGFloat, cards: Int, typeScale: CGFloat = 1) {
        let count = CGFloat(max(cards, 1))
        let gaps = (count - 1) * Self.spacing
        let smallest = Self.minimumCard * typeScale
        let largest = Self.maximumCard * typeScale
        let wanted = max(Self.minimumPanel, count * largest + gaps + 2 * Self.padding)
        panelWidth = min(max(width - 2 * Self.margin, 0), wanted)
        let row = max(panelWidth - 2 * Self.padding, 0)
        let share = (row - gaps) / count
        if share >= smallest {
            scrolls = false
            cardWidth = min(share, largest)
        } else {
            scrolls = true
            // Two and a bit: the bit says there is more to the side.
            cardWidth = min(row, max(smallest, (row - 2 * Self.spacing) / 2.3))
        }
    }

    /// The room a card's diagram has.
    var diagramSize: CGSize {
        let width = max(cardWidth - 2 * Self.cardPadding, 0)
        return CGSize(width: width, height: min(max(width * 0.6, 52), 88))
    }
}

/// One moment of a card's diagram: the host's monitor on the left, this
/// device's screen on the right, and the desktop each is showing.
///
/// - Mirror: the monitor's desktop, and the same thing small on the phone,
///   with bars where the shapes differ. A window is dragged about, on both.
/// - Mirror fitted: the monitor's desktop takes the phone's shape, its
///   windows moving to suit, until it fills the phone and the monitor has the
///   bars. Then back.
/// - New display: the monitor keeps its desktop. An empty one the phone's
///   shape comes out from behind it and into the phone.
/// - App mode: the monitor keeps its desktop. The phone shows one focused app
///   window at a time above a floating iOS-style app dock.
struct ScreenDisplayDiagramScene: Equatable {
    struct Desktop: Equatable {
        var frame: CGRect
        var windows: [CGRect]
        /// How big its menu bar, Dock and title bars are drawn: 1 is the
        /// monitor's own, at the monitor's size.
        var scale: CGFloat
        var opacity: CGFloat = 1
        /// When non-zero, paints a floating iOS-style app dock with this many
        /// icon slots instead of the macOS Dock bar.
        var appDockIcons: Int = 0
        /// Highlighted icon slot in the floating app dock.
        var activeAppIndex: Int = 0
    }

    /// The monitor's shape, width over height.
    static let monitorAspect: CGFloat = 1.6
    /// Seconds a loop takes.
    static let period: Double = 6

    /// The monitor's screen, and its stand.
    var monitor: CGRect
    var neck: CGRect
    var foot: CGRect
    /// This device's screen.
    var phone: CGRect
    /// What the monitor shows. The rest of it is bars.
    var monitorDesktop: Desktop
    /// What the phone shows. A new display on its way there is not yet
    /// inside the phone: it is painted under the monitor.
    var phoneDesktop: Desktop

    /// Where a loop is, `0..<1`, at `time` seconds.
    static func progress(at time: Double) -> Double {
        let turns = time / period
        return turns - turns.rounded(.down)
    }

    /// `choice`'s diagram in `size`, for a viewer `viewerAspect` wide over
    /// high, `progress` (`0...1`) through its loop. No progress is the still
    /// one: what the choice ends up as, for Reduce Motion.
    init(_ choice: ScreenDisplayChoice, in size: CGSize, viewerAspect: CGFloat, at progress: Double?) {
        // A sliver of a phone would say nothing; nor would no size at all.
        let aspect = viewerAspect.isFinite ? min(max(viewerAspect, 0.45), 2.2) : 0.5
        let room = CGRect(origin: .zero, size: size)
            .insetBy(dx: size.width * 0.04, dy: size.height * 0.06)
        let gap = room.width * 0.08
        let phoneSize = Self.fit(aspect, in: CGSize(width: room.width * 0.34, height: room.height * 0.92))
        // The stand is a sixth of the screen's height again.
        let stand: CGFloat = 0.16
        let monitorSize = Self.fit(Self.monitorAspect, in: CGSize(
            width: room.width - phoneSize.width - gap,
            height: room.height / (1 + stand)
        ))
        let left = room.midX - (monitorSize.width + gap + phoneSize.width) / 2
        let monitor = CGRect(
            origin: CGPoint(x: left, y: room.midY - monitorSize.height * (1 + stand) / 2),
            size: monitorSize
        )
        let phone = CGRect(
            origin: CGPoint(x: monitor.maxX + gap, y: room.midY - phoneSize.height / 2),
            size: phoneSize
        )
        self.monitor = monitor
        self.phone = phone
        neck = CGRect(
            x: monitor.midX - monitor.width * 0.05, y: monitor.maxY,
            width: monitor.width * 0.1, height: monitor.height * 0.11
        )
        foot = CGRect(
            x: monitor.midX - monitor.width * 0.17, y: neck.maxY,
            width: monitor.width * 0.34, height: monitor.height * (stand - 0.11)
        )

        // The phone's shape, as large as the monitor shows it.
        let fitted = Self.centred(Self.fit(aspect, in: monitor.size), in: monitor)
        switch choice {
        case .mirror:
            // Out and back, once a loop.
            let drag = progress.map { CGFloat(0.5 - 0.5 * cos(2 * .pi * $0)) } ?? 0
            let small = Self.centred(Self.fit(Self.monitorAspect, in: phone.size), in: phone)
            monitorDesktop = Desktop(frame: monitor, windows: Self.windows(in: monitor, drag: drag), scale: 1)
            phoneDesktop = Desktop(
                frame: small,
                windows: Self.windows(in: small, drag: drag),
                scale: small.width / monitor.width
            )

        case .mirrorFitted:
            let fit = progress.map { Self.ramp($0, 0.12, 0.38) - Self.ramp($0, 0.7, 0.92) } ?? 1
            let onMonitor = Self.blend(monitor, fitted, fit)
            let onPhone = Self.centred(
                Self.fit(onMonitor.width / onMonitor.height, in: phone.size),
                in: phone
            )
            monitorDesktop = Desktop(frame: onMonitor, windows: Self.windows(in: onMonitor), scale: 1)
            phoneDesktop = Desktop(
                frame: onPhone,
                windows: Self.windows(in: onPhone),
                scale: onPhone.width / onMonitor.width
            )

        case .newDisplay:
            // A third of a loop behind the fitted card, so the two beside
            // each other don't move at once.
            let turn = progress.map { ($0 + 0.65).truncatingRemainder(dividingBy: 1) }
            // Most of a loop is the phone with its display; then it goes, and comes again.
            let travel = turn.map { Self.ramp($0, 0.06, 0.4) } ?? 1
            let shown = turn.map { Self.ramp($0, 0.04, 0.14) - Self.ramp($0, 0.84, 0.96) } ?? 1
            // Behind the monitor, against its right edge.
            let hiddenSize = Self.fit(aspect, in: CGSize(
                width: monitor.width * 0.8, height: monitor.height * 0.8
            ))
            let hidden = CGRect(
                origin: CGPoint(
                    x: monitor.maxX - monitor.width * 0.04 - hiddenSize.width,
                    y: monitor.midY - hiddenSize.height / 2
                ),
                size: hiddenSize
            )
            let frame = Self.blend(hidden, phone, travel)
            monitorDesktop = Desktop(frame: monitor, windows: Self.windows(in: monitor), scale: 1)
            // Made for the phone: its furniture is the size a fitted mirror's is.
            phoneDesktop = Desktop(frame: frame, windows: [], scale: frame.width / fitted.width, opacity: shown)

        case .appMode:
            // Smoothly breathes between two app window framings while cycling
            // the active icon in the floating app dock below.
            let phase = progress.map { CGFloat(0.5 - 0.5 * cos(2 * .pi * $0)) } ?? 0
            let activeIndex = progress.map { $0 >= 0.5 ? 2 : 1 } ?? 1
            let scale = fitted.width > 0 ? phone.width / fitted.width : 1
            monitorDesktop = Desktop(frame: monitor, windows: Self.windows(in: monitor), scale: 1)
            phoneDesktop = Desktop(
                frame: phone,
                windows: Self.focusedAppWindow(in: phone, phase: phase),
                scale: scale,
                opacity: 1,
                appDockIcons: 4,
                activeAppIndex: activeIndex
            )
        }
    }

    /// A single focused app window inside `frame`, leaving room for the menu
    /// bar above and the floating iOS-style app dock below.
    static func focusedAppWindow(in frame: CGRect, phase: CGFloat = 0) -> [CGRect] {
        guard frame.width > 0, frame.height > 0 else { return [] }
        let first = CGRect(x: 0.08, y: 0.14, width: 0.84, height: 0.60)
        let second = CGRect(x: 0.11, y: 0.16, width: 0.78, height: 0.56)
        let unit = blend(first, second, phase)
        return [CGRect(
            x: frame.minX + unit.minX * frame.width,
            y: frame.minY + unit.minY * frame.height,
            width: unit.width * frame.width,
            height: unit.height * frame.height
        )]
    }

    /// A desktop's two windows. Side by side on one the monitor's shape,
    /// one above the other on a tall one, and between the two in between.
    /// `drag` (`0...1`) is how far the second has been dragged over the first.
    static func windows(in frame: CGRect, drag: CGFloat = 0) -> [CGRect] {
        guard frame.width > 0, frame.height > 0 else { return [] }
        let stacked = min(max((monitorAspect - frame.width / frame.height) / (monitorAspect - 0.75), 0), 1)
        let wide = [
            CGRect(x: 0.07, y: 0.2, width: 0.46, height: 0.56),
            CGRect(x: 0.6, y: 0.3, width: 0.33, height: 0.42),
        ]
        let tall = [
            CGRect(x: 0.1, y: 0.15, width: 0.8, height: 0.33),
            CGRect(x: 0.1, y: 0.53, width: 0.8, height: 0.3),
        ]
        return zip(wide, tall).enumerated().map { index, pair in
            var unit = blend(pair.0, pair.1, stacked)
            if index == 1 {
                unit.origin.x -= 0.18 * drag
                unit.origin.y += 0.1 * drag
            }
            return CGRect(
                x: frame.minX + unit.minX * frame.width,
                y: frame.minY + unit.minY * frame.height,
                width: unit.width * frame.width,
                height: unit.height * frame.height
            )
        }
    }

    /// The largest size of shape `aspect` (width over height) inside `box`.
    static func fit(_ aspect: CGFloat, in box: CGSize) -> CGSize {
        guard aspect > 0, box.width > 0, box.height > 0 else { return .zero }
        return box.width / box.height > aspect
            ? CGSize(width: box.height * aspect, height: box.height)
            : CGSize(width: box.width, height: box.width / aspect)
    }

    private static func centred(_ size: CGSize, in rect: CGRect) -> CGRect {
        CGRect(
            x: rect.midX - size.width / 2, y: rect.midY - size.height / 2,
            width: size.width, height: size.height
        )
    }

    private static func blend(_ from: CGRect, _ to: CGRect, _ amount: CGFloat) -> CGRect {
        CGRect(
            x: from.minX + (to.minX - from.minX) * amount,
            y: from.minY + (to.minY - from.minY) * amount,
            width: from.width + (to.width - from.width) * amount,
            height: from.height + (to.height - from.height) * amount
        )
    }

    /// 0 before `start`, 1 after `end`, eased between.
    private static func ramp(_ value: Double, _ start: Double, _ end: Double) -> CGFloat {
        let x = min(max((value - start) / (end - start), 0), 1)
        return CGFloat(x * x * (3 - 2 * x))
    }
}
