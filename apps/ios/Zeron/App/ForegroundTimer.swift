// A repeating main-thread timer for UI that ages on its own (elapsed
// labels, relative times, staleness): it only ticks while the app is in the
// foreground. `didEnterBackground` stops it and `willEnterForeground`
// re-arms it (firing once first, so the label catches up), because the
// process keeps running under PiP, a voice call or the delivery background
// task, and the profiler showed those timers ticking there for nothing.

import UIKit

@MainActor
final class ForegroundTimer {
    private let interval: TimeInterval
    private let tolerance: TimeInterval
    private let firesOnResume: Bool
    private let fire: () -> Void
    private var timer: Timer?
    private var observers: [NSObjectProtocol] = []
    /// Set by `start`/`stop`: whether the owner wants ticks at all. The
    /// timer itself is also nil while the app is in the background.
    private(set) var isArmed = false

    /// `firesOnResume`: call `fire` when the app comes back to the
    /// foreground (off when the owner refreshes on foreground itself).
    init(interval: TimeInterval, tolerance: TimeInterval, firesOnResume: Bool = true, fire: @escaping () -> Void) {
        self.interval = interval
        self.tolerance = tolerance
        self.firesOnResume = firesOnResume
        self.fire = fire
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.schedule(false) }
            },
            center.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self, self.isArmed else { return }
                    if self.firesOnResume { self.fire() }
                    self.schedule(true)
                }
            },
        ]
    }

    deinit {
        timer?.invalidate()
        observers.forEach(NotificationCenter.default.removeObserver)
    }

    /// Ticking right now (armed, foregrounded).
    var isRunning: Bool { timer != nil }

    /// Idempotent: an armed timer keeps its phase.
    func start() {
        guard !isArmed else { return }
        isArmed = true
        schedule(UIApplication.shared.applicationState != .background)
    }

    func stop() {
        isArmed = false
        schedule(false)
    }

    private func schedule(_ on: Bool) {
        guard on, isArmed else {
            timer?.invalidate()
            timer = nil
            return
        }
        guard timer == nil else { return }
        let timer = Timer(timeInterval: interval, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.fire() }
        }
        timer.tolerance = tolerance
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
    }
}
