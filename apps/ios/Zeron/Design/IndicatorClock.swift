// The one clock behind every looping indicator (the status spinners, the
// shimmer over a running tool group's title).
//
// A repeating Core Animation keeps the render server compositing at the
// display's full rate for as long as it is on screen, and one spinner in a
// list is enough to hold it there. These indicators step a few times a
// second instead: the app sets the next frame, the render server draws it,
// and the display rests in between. Indicators that are hidden or scrolled
// out of view get no frames, and with nothing looping in a window the clock
// is stopped. See docs/ios-energy-profile-2026-11-pass4.md.

import UIKit

/// A view that loops while it is on screen.
@MainActor
protocol IndicatorClockClient: UIView {
    /// Clock ticks between two of its frames: 1 steps at
    /// `IndicatorClock.rate`, 2 at half of it.
    var ticksPerFrame: Int { get }
    /// Set by a container that hides the view without taking it out of the
    /// window (a pooled transcript row), so it stops asking for ticks.
    var isClockPaused: Bool { get set }
    /// Show the frame for `tick`. Layer changes here are not animated.
    func show(tick: Int)
}

@MainActor
final class IndicatorClock {
    static let shared = IndicatorClock()
    /// Ticks per second at the finest step.
    static let rate: Double = 16

    /// Ticks per timer fire while every client is out of view: nothing tells
    /// the clock that one scrolled back in, so it looks again at this pace.
    static let idleStride = 4

    private let clients = NSHashTable<UIView>.weakObjects()
    private var timer: ForegroundTimer?
    /// Ticks per timer fire: the smallest `ticksPerFrame` in view,
    /// `idleStride` when no client is in view, 0 (no timer) without clients.
    private(set) var stride = 0
    private(set) var tick = 0

    /// Ticking right now (something loops on screen, app in the foreground).
    var isRunning: Bool { timer?.isRunning == true }

    func add(_ client: IndicatorClockClient) {
        guard !clients.contains(client) else { return }
        clients.add(client)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        client.show(tick: tick)
        CATransaction.commit()
        if timer == nil { reschedule() }
    }

    /// The timer is matched to who is left on its next fire, not here: a
    /// streaming row rebuilds its indicators many times a second, and
    /// restarting the timer for each would keep it from ever firing.
    func remove(_ client: IndicatorClockClient) {
        clients.remove(client)
    }

    /// Pause or resume every indicator under `root` (a row going into or out
    /// of the reuse pool).
    static func setPaused(_ paused: Bool, under root: UIView) {
        if let client = root as? IndicatorClockClient, client.isClockPaused != paused {
            client.isClockPaused = paused
        }
        for view in root.subviews { setPaused(paused, under: view) }
    }

    /// Advance one timer period. The timer calls this; tests step with it.
    func fire() {
        let inView = reschedule()
        guard stride > 0 else { return }
        tick = (tick / stride + 1) * stride
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for client in inView where tick % client.ticksPerFrame == 0 {
            client.show(tick: tick)
        }
        CATransaction.commit()
    }

    /// Match the timer to the clients in view, which it returns.
    @discardableResult
    private func reschedule() -> [IndicatorClockClient] {
        let live = clients.allObjects.compactMap { $0 as? IndicatorClockClient }
        let inView = live.filter(\.isInView)
        let wanted = live.isEmpty ? 0 : inView.map(\.ticksPerFrame).min() ?? Self.idleStride
        guard wanted != stride else { return inView }
        stride = wanted
        timer?.stop()
        timer = nil
        guard wanted > 0 else { return inView }
        let interval = Double(wanted) / Self.rate
        let timer = ForegroundTimer(interval: interval, tolerance: interval / 8, firesOnResume: false) { [weak self] in
            self?.fire()
        }
        timer.start()
        self.timer = timer
        return inView
    }
}

private extension UIView {
    /// In its window's bounds with no hidden or faded-out view above it.
    var isInView: Bool {
        guard let window, convert(bounds, to: nil).intersects(window.bounds) else { return false }
        var view = superview
        while let v = view {
            if v.isHidden || v.alpha <= 0 { return false }
            view = v.superview
        }
        return true
    }
}
