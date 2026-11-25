// Remote control from the iOS viewer: a virtual cursor driven by gestures,
// coalesced and flushed to the host at 60 Hz.
//
// By default the phone screen is a *trackpad*, not a touchscreen mirror:
// one-finger pans move the cursor relatively (a fingertip is far too blunt to
// hit a 22 pt macOS button absolutely) and taps click where the cursor is. In
// Touch mode (`ScreenInputMode`) it is the remote screen instead: a tap clicks
// where it lands and a drag scrolls what is under it. Either way three-finger
// pans scroll, double-tap-and-drag holds the button down, and two fingers
// remain available for zoomed viewport panning and right click. The host
// captures with the system cursor hidden, so the overlay drawn at `cursor` is
// the only pointer.

import Foundation
import QuartzCore
import SwiftUI

/// Where an aspect-fit (`resizeAspect`) video of `video` pixels lands inside
/// `container` points. The cursor overlay positions itself in this rect so it
/// sits on the picture, never on the letterbox bars.
func aspectFitRect(video: CGSize, in container: CGSize) -> CGRect? {
    guard video.width > 0, video.height > 0,
          container.width > 0, container.height > 0
    else { return nil }
    let scale = min(container.width / video.width, container.height / video.height)
    let size = CGSize(width: video.width * scale, height: video.height * scale)
    return CGRect(
        x: (container.width - size.width) / 2,
        y: (container.height - size.height) / 2,
        width: size.width,
        height: size.height
    )
}

/// What one finger on the picture means. The user's pick is kept across shares.
enum ScreenInputMode: String, CaseIterable {
    /// Drag moves the cursor, tap clicks where the cursor is.
    case trackpad
    /// Tap clicks where it lands and the cursor jumps there; drag scrolls.
    case touch

    private static let key = "screenShare.inputMode"

    static func stored(in defaults: UserDefaults = .standard) -> ScreenInputMode {
        defaults.string(forKey: key).flatMap(ScreenInputMode.init(rawValue:)) ?? .trackpad
    }

    func store(in defaults: UserDefaults = .standard) {
        defaults.set(rawValue, forKey: Self.key)
    }

    var other: ScreenInputMode { self == .trackpad ? .touch : .trackpad }
}

/// Where `location` falls on a picture drawn in `picture` (same coordinate
/// space), `0...1` from its top-left. Nil off the picture: the letterbox is
/// not part of the remote screen.
func normalizedPoint(_ location: CGPoint, inPicture picture: CGRect) -> CGPoint? {
    guard picture.width > 0, picture.height > 0,
          location.x >= picture.minX, location.x <= picture.maxX,
          location.y >= picture.minY, location.y <= picture.maxY
    else { return nil }
    return CGPoint(
        x: (location.x - picture.minX) / picture.width,
        y: (location.y - picture.minY) / picture.height
    )
}

/// What a touch that lands soon after a tap is taken for.
enum ScreenTapFollowUp {
    /// A second touch this soon after a tap belongs with it.
    static let window: TimeInterval = 0.45
    /// Touch mode: how far from the tap a touch can land and still continue
    /// it into a drag. Farther is a new gesture somewhere else.
    static let dragReach: CGFloat = 48
    /// Touch mode: a second tap this near the first is aimed at the same spot.
    static let repeatReach: CGFloat = 24

    /// The touch can become a press-and-drag (double-tap-and-drag). A trackpad
    /// doesn't care where on it the second tap lands; a touchscreen does.
    static func continuesIntoDrag(elapsed: TimeInterval, distance: CGFloat, mode: ScreenInputMode) -> Bool {
        guard elapsed >= 0, elapsed <= window else { return false }
        return mode == .trackpad || distance <= dragReach
    }

    /// Touch mode: the tap repeats the last one, and clicks exactly where that
    /// did. A fingertip never lands twice within the few points the host
    /// allows a double click.
    static func repeatsTap(elapsed: TimeInterval, distance: CGFloat) -> Bool {
        elapsed >= 0 && elapsed <= window && distance <= repeatReach
    }
}

/// Virtual-cursor state plus the 60 Hz input pump. Mirrors the semantics of
/// `crates/screen-wire`'s `InputPump`: moves collapse to the newest position,
/// scrolls sum their deltas, clicks and holds always pass through, and each
/// flush sends one monotonically numbered batch datagram.
@MainActor
@Observable
final class ScreenInputController {
    /// Cursor position, normalized `0...1` in frame space, origin top-left.
    private(set) var cursor = CGPoint(x: 0.5, y: 0.5)
    private(set) var cursorVisible = true
    /// The left button is held (double-tap-and-drag in flight).
    private(set) var dragging = false
    /// Trackpad or touch. Kept in `defaults` for the next share.
    var mode: ScreenInputMode {
        didSet { if mode != oldValue { mode.store(in: defaults) } }
    }

    /// How much faster the cursor sweeps than the finger: a full-width swipe
    /// should not be needed three times to cross the desktop.
    private let gain: CGFloat = 1.4
    /// Finger travel worth one scroll line, roughly a text line at arm's
    /// length.
    private let pointsPerScrollLine: CGFloat = 24

    private var pending: [ScreenWire.InputEvent] = []
    private var sequence: UInt64 = 0
    private var pump: Task<Void, Never>?
    private var authoritativeSuppressedUntil: TimeInterval = 0
    @ObservationIgnored private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        mode = .stored(in: defaults)
    }

    /// Starts the 60 Hz flush loop toward `client`. Idempotent per session:
    /// starting again replaces the previous loop.
    func start(client: ScreenP2PClient) {
        stop()
        pump = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(16))
                guard let self else { return }
                if let batch = self.flush() {
                    await client.sendInput(batch)
                }
            }
        }
    }

    func stop() {
        if dragging {
            setDragging(false)
        }
        pump?.cancel()
        pump = nil
        pending.removeAll()
    }

    /// One-finger pan: relative cursor movement. `delta` is finger travel in
    /// points; `over` is the size of the surface it was measured on.
    func move(by delta: CGSize, over size: CGSize) {
        guard size.width > 0, size.height > 0 else { return }
        cursor.x = (cursor.x + delta.width * gain / size.width).clamped01
        cursor.y = (cursor.y + delta.height * gain / size.height).clamped01
        cursorVisible = true
        authoritativeSuppressedUntil = CACurrentMediaTime() + 0.35
        queue(.pointerMove(x: Float(cursor.x), y: Float(cursor.y)))
    }

    /// A zoom-aware surface has already converted finger travel into frame
    /// coordinates. Keep that geometry out of the transport pump.
    func move(byNormalized delta: CGPoint) {
        guard delta.x.isFinite, delta.y.isFinite else { return }
        cursor.x = (cursor.x + delta.x).clamped01
        cursor.y = (cursor.y + delta.y).clamped01
        cursorVisible = true
        authoritativeSuppressedUntil = CACurrentMediaTime() + 0.35
        queue(.pointerMove(x: Float(cursor.x), y: Float(cursor.y)))
    }

    /// Touch mode: the pointer goes to where the finger is on the picture.
    func move(toNormalized point: CGPoint) {
        guard point.x.isFinite, point.y.isFinite else { return }
        cursor = CGPoint(x: point.x.clamped01, y: point.y.clamped01)
        cursorVisible = true
        authoritativeSuppressedUntil = CACurrentMediaTime() + 0.35
        queue(.pointerMove(x: Float(cursor.x), y: Float(cursor.y)))
    }

    /// Reconciles the optimistic local pointer with the host's authoritative
    /// cursor without echoing another move back over the wire.
    func updateAuthoritativeCursor(
        x: UInt32,
        y: UInt32,
        visible: Bool,
        videoSize: CGSize,
        at now: TimeInterval = CACurrentMediaTime()
    ) {
        guard videoSize.width > 0, videoSize.height > 0 else { return }
        let authoritative = CGPoint(
            x: (CGFloat(x) / videoSize.width).clamped01,
            y: (CGFloat(y) / videoSize.height).clamped01
        )
        let acknowledgement = abs(authoritative.x - cursor.x) <= 2 / videoSize.width
            && abs(authoritative.y - cursor.y) <= 2 / videoSize.height
        if now < authoritativeSuppressedUntil, !acknowledgement {
            return
        }
        authoritativeSuppressedUntil = 0
        cursorVisible = visible
        if visible {
            cursor = authoritative
        }
    }

    /// Touch mode: the cursor jumps to `point` and clicks there.
    func tap(at point: CGPoint, button: ScreenWire.PointerButton = .left) {
        move(toNormalized: point)
        tap(button: button)
    }

    /// Trackpad mode: a tap clicks where the cursor is, never where the finger
    /// landed.
    func tap(button: ScreenWire.PointerButton = .left) {
        let (x, y) = (Float(cursor.x), Float(cursor.y))
        queue(.pointerButton(button: button, pressed: true, x: x, y: y))
        queue(.pointerButton(button: button, pressed: false, x: x, y: y))
    }

    /// Touch mode: hold or release the left button under the finger.
    func setDragging(_ active: Bool, at point: CGPoint) {
        move(toNormalized: point)
        setDragging(active)
    }

    /// Double-tap-and-drag: hold or release the left button at the cursor.
    func setDragging(_ active: Bool) {
        guard active != dragging else { return }
        dragging = active
        queue(.pointerButton(
            button: .left,
            pressed: active,
            x: Float(cursor.x),
            y: Float(cursor.y)
        ))
    }

    /// Three-finger pan, or one finger in Touch mode: scroll at the cursor.
    /// Natural direction — content follows the fingers, matching the wire
    /// contract's "positive dy scrolls content up".
    func scroll(by delta: CGSize) {
        let dx = Float(delta.width / pointsPerScrollLine)
        let dy = Float(delta.height / pointsPerScrollLine)
        guard dx != 0 || dy != 0 else { return }
        queue(.scroll(dx: dx, dy: dy, x: Float(cursor.x), y: Float(cursor.y)))
    }

    /// One macOS virtual key transaction. Press and release stay adjacent in
    /// the same ordered batch and release retries are handled by the QUIC
    /// session.
    func pressKey(_ keycode: UInt16, modifiers: ScreenWire.Modifiers = []) {
        key(keycode, pressed: true, modifiers: modifiers)
        key(keycode, pressed: false, modifiers: modifiers)
    }

    /// One side of a hardware key. Software keys use `pressKey`, which pairs both.
    func key(_ keycode: UInt16, pressed: Bool, modifiers: ScreenWire.Modifiers = []) {
        queue(.key(keycode: keycode, pressed: pressed, modifiers: modifiers))
    }

    private func queue(_ event: ScreenWire.InputEvent) {
        switch (pending.last, event) {
        case (.pointerMove, .pointerMove):
            pending[pending.count - 1] = event
        case let (.scroll(pdx, pdy, _, _), .scroll(dx, dy, x, y)):
            pending[pending.count - 1] = .scroll(dx: pdx + dx, dy: pdy + dy, x: x, y: y)
        default:
            pending.append(event)
        }
    }

    /// Everything queued since the last flush, as one numbered batch. Split
    /// at both the wire's 255-event cap and the QUIC minimum-MTU budget; `nil`
    /// when there is nothing to send.
    func flush() -> ScreenWire.InputBatch? {
        guard !pending.isEmpty else { return nil }
        let headerBytes = 1 + 8 + 1
        var encodedBytes = headerBytes
        var take = 0
        for event in pending.prefix(Int(UInt8.max)) {
            guard encodedBytes + event.encodedLength <= ScreenWire.maxDatagramLength else {
                break
            }
            encodedBytes += event.encodedLength
            take += 1
        }
        if take > 0, take < pending.count {
            let splitsReleasePair: Bool = switch (pending[take - 1], pending[take]) {
            case let (
                .key(downCode, true, downModifiers),
                .key(upCode, false, upModifiers)
            ):
                downCode == upCode && downModifiers == upModifiers
            case let (
                .pointerButton(downButton, true, _, _),
                .pointerButton(upButton, false, _, _)
            ):
                downButton == upButton
            default:
                false
            }
            if splitsReleasePair { take -= 1 }
        }
        // Every event kind individually fits, so this only protects against a
        // future wire extension accidentally making the pump wedge forever.
        guard take > 0 else {
            pending.removeFirst()
            return nil
        }
        let events = Array(pending.prefix(take))
        pending.removeFirst(take)
        sequence += 1
        return ScreenWire.InputBatch(sequence: sequence, events: events)
    }
}

private extension CGFloat {
    var clamped01: CGFloat { Swift.min(Swift.max(self, 0), 1) }
}
