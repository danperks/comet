// A screen share on a half-folded iPhone Duo. Stood up like a laptop, the
// fold runs across the screen and the two halves face different ways, so the
// viewer gives each a job: the far half shows the remote display, the near
// half is a trackpad (and holds the keyboard when it is up).
//
// iOS 27.1 reports the fold as a division reserved region of a view
// (`GeometryProxy.reservedRegions(kind: .division)`: its frame in the view,
// margins included, active only while the device is folded) and the hinge's
// status separately (`onHingeChange`). The panes come from the region; the
// hinge only vetoes. Everything here is plain geometry, so it is unit-tested;
// `ScreenViewerView` does the reading.
//
// https://developer.apple.com/documentation/swiftui/reservedregion
// https://developer.apple.com/videos/play/tech-talks/111463/ (regions, layout)
// https://developer.apple.com/videos/play/tech-talks/111464/ (the hinge)

import CoreGraphics

/// How far open the hinge is, as far as iOS says.
enum ScreenFoldPosture: Equatable {
    /// No hinge, or nothing heard from it yet.
    case unknown
    case closed
    case partiallyOpen
    case fullyOpen
}

/// The fold where it crosses the viewer, in the viewer's coordinates.
struct ScreenFoldDivision: Equatable, Sendable {
    var frame: CGRect
    /// False while the device lies flat: there is a fold, but nothing to avoid.
    var isActive: Bool
}

/// The two halves of a folded viewer, in the viewer's coordinates. Neither
/// reaches into the fold.
struct ScreenFoldPanes: Equatable {
    /// The far half: the remote display, and nothing else.
    var display: CGRect
    /// The near half: a trackpad, with the keyboard over its lower part when
    /// that is up.
    var controls: CGRect

    /// What `safeArea` (the screen's, less the keyboard while it is up) leaves
    /// of a pane.
    static func room(in pane: CGRect, safeArea: CGRect) -> CGRect {
        let room = pane.intersection(safeArea)
        return room.isNull ? .zero : room
    }

    /// Where the dock goes: the trackpad, so it never straddles the fold or
    /// covers the picture. A keyboard that leaves no room for its handle there
    /// sends it up to the display instead.
    func dockArea(safeArea: CGRect, handle: CGFloat) -> CGRect {
        let trackpad = Self.room(in: controls, safeArea: safeArea)
        if trackpad.height >= handle, trackpad.width >= handle { return trackpad }
        return Self.room(in: display, safeArea: safeArea)
    }
}

enum ScreenFoldLayout {
    /// A half thinner than this is no use as a display or a trackpad.
    static let minimumPane: CGFloat = 160

    /// The panes of a viewer of `container` size, or nil to stay full screen:
    /// on a phone that doesn't fold, on a Duo that is flat or shut, and when
    /// the fold runs down the screen (held like a book: the keyboard comes up
    /// across the bottom of both halves there, so the display's couldn't be
    /// kept clear of it).
    ///
    /// An unknown posture goes by the region alone: the hinge is first heard
    /// from when it moves, which can be after the viewer opens already folded.
    static func panes(
        in container: CGSize,
        divisions: [ScreenFoldDivision],
        posture: ScreenFoldPosture
    ) -> ScreenFoldPanes? {
        guard posture == .partiallyOpen || posture == .unknown,
              container.width > 0, container.height > 0
        else { return nil }
        let bounds = CGRect(origin: .zero, size: container)
        for division in divisions where division.isActive {
            let fold = division.frame.standardized.intersection(bounds)
            // Across the whole width, and wider than it is thick: a fold that
            // runs side to side.
            guard !fold.isNull, fold.width >= fold.height,
                  fold.minX <= 0.5, fold.maxX >= container.width - 0.5
            else { continue }
            let display = CGRect(x: 0, y: 0, width: container.width, height: fold.minY)
            let controls = CGRect(
                x: 0, y: fold.maxY,
                width: container.width, height: container.height - fold.maxY
            )
            guard display.height >= minimumPane, controls.height >= minimumPane else { continue }
            return ScreenFoldPanes(display: display, controls: controls)
        }
        return nil
    }
}
