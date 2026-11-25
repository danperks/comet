import XCTest
@testable import Zeron

/// The timers and display links that age UI stop when nobody can see them:
/// off screen, pooled, or with the app in the background.
@MainActor
final class EnergyGatingTests: XCTestCase {
    private let center = NotificationCenter.default

    private func background() {
        center.post(name: UIApplication.didEnterBackgroundNotification, object: nil)
    }

    private func foreground() {
        center.post(name: UIApplication.willEnterForegroundNotification, object: nil)
    }

    override func tearDown() {
        // A test that backgrounded leaves the static flags foregrounded.
        foreground()
    }

    func testForegroundTimerStopsInTheBackgroundAndResumesFiringOnce() {
        var fired = 0
        let timer = ForegroundTimer(interval: 60, tolerance: 1) { fired += 1 }
        XCTAssertFalse(timer.isRunning)
        timer.start()
        XCTAssertTrue(timer.isRunning)
        background()
        XCTAssertFalse(timer.isRunning, "no ticks while backgrounded")
        XCTAssertTrue(timer.isArmed)
        XCTAssertEqual(fired, 0)
        foreground()
        XCTAssertTrue(timer.isRunning)
        XCTAssertEqual(fired, 1, "the label catches up once on return")
        timer.stop()
        XCTAssertFalse(timer.isRunning)
        foreground()
        XCTAssertFalse(timer.isRunning, "a stopped timer doesn't come back with the app")
        XCTAssertEqual(fired, 1)
    }

    func testForegroundTimerCanStayQuietOnResume() {
        var fired = 0
        let timer = ForegroundTimer(interval: 60, tolerance: 1, firesOnResume: false) { fired += 1 }
        timer.start()
        background()
        foreground()
        XCTAssertTrue(timer.isRunning)
        XCTAssertEqual(fired, 0)
    }

    /// The "Working… 12s" second-hand ticks only for a row that is on
    /// screen: not before it joins a window, not while its row sits hidden
    /// in the reuse pool, not in the background.
    func testWorkingIndicatorTicksOnlyWhileVisible() {
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 320, height: 480))
        window.makeKeyAndVisible()
        let row = RowView(frame: CGRect(x: 0, y: 0, width: 320, height: 40))
        let indicator = WorkingIndicatorView(since: Date(), streaming: false)
        row.addSubview(indicator)
        XCTAssertFalse(indicator.isTicking, "no window yet")
        window.addSubview(row)
        XCTAssertTrue(indicator.isTicking)
        row.isHidden = true
        XCTAssertFalse(indicator.isTicking, "pooled rows stay in the window, hidden")
        row.isHidden = false
        XCTAssertTrue(indicator.isTicking)
        background()
        XCTAssertFalse(indicator.isTicking)
        foreground()
        XCTAssertTrue(indicator.isTicking)
        row.removeFromSuperview()
        XCTAssertFalse(indicator.isTicking)

        XCTAssertFalse(WorkingIndicatorView(since: nil, streaming: true).isTicking, "nothing to count without a start time")
    }

    /// A spinner is stepped by the shared clock, a few frames a second, and
    /// only while it can be seen. It carries no repeating Core Animation: one
    /// of those keeps the display compositing at its full rate.
    func testSpinnersStepOnTheSharedClockOnlyWhileVisible() {
        let clock = IndicatorClock.shared
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 320, height: 480))
        window.makeKeyAndVisible()
        let row = RowView(frame: CGRect(x: 0, y: 0, width: 320, height: 40))
        let glyph = StatusGlyph(.spinner)
        glyph.frame = CGRect(x: 8, y: 8, width: 12, height: 12)
        row.addSubview(glyph)
        let cells = glyph.layer.sublayers ?? []
        XCTAssertEqual(cells.count, 8, "six cells, the check layer and the symbol view")
        /// Whether a spinner frame's worth of clock time moves the glyph.
        func steps() -> Bool {
            let before = cells.map(\.opacity)
            for _ in 0..<glyph.ticksPerFrame { clock.fire() }
            return cells.map(\.opacity) != before
        }

        XCTAssertFalse(steps(), "no window yet")
        window.addSubview(row)
        XCTAssertTrue(glyph.isSpinning)
        XCTAssertTrue(clock.isRunning)
        XCTAssertTrue(steps())
        XCTAssertTrue(cells.allSatisfy { $0.animationKeys() == nil }, "stepped, not animated")
        let lit = cells.filter { $0.opacity > 0.99 }
        XCTAssertEqual(lit.count, 3, "one cell of the ring is lit (the others are the hidden check layer and symbol view)")

        row.isHidden = true
        XCTAssertFalse(steps(), "pooled rows stay in the window, hidden")
        row.isHidden = false
        XCTAssertTrue(steps())
        glyph.isHidden = true
        XCTAssertFalse(steps())
        glyph.isHidden = false
        XCTAssertTrue(steps())
        glyph.alpha = 0
        XCTAssertFalse(steps(), "a loader faded out")
        glyph.alpha = 1
        XCTAssertTrue(steps())
        row.alpha = 0
        XCTAssertFalse(steps())
        row.alpha = 1
        row.frame.origin.y = 600
        XCTAssertFalse(steps(), "scrolled out of the window")
        row.frame.origin.y = 0
        XCTAssertTrue(steps())
        glyph.kind = .dot(.red)
        XCTAssertFalse(glyph.isSpinning, "a dot has nothing to step")
        glyph.kind = .trailer
        XCTAssertTrue(glyph.isSpinning)
        XCTAssertTrue(clock.isRunning)

        background()
        XCTAssertFalse(clock.isRunning, "no ticks while backgrounded")
        foreground()
        XCTAssertTrue(clock.isRunning)

        row.removeFromSuperview()
        XCTAssertFalse(glyph.isSpinning)
        let frozen = (glyph.layer.sublayers ?? []).map(\.opacity)
        for _ in 0..<glyph.ticksPerFrame { clock.fire() }
        XCTAssertEqual((glyph.layer.sublayers ?? []).map(\.opacity), frozen, "off the window: no more frames")
    }

    /// The status pill sits hidden above every composer; its spinner asks
    /// for frames only while a banner shows.
    func testStatusPillSpinsOnlyWithABanner() {
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 320, height: 480))
        window.makeKeyAndVisible()
        let pill = StatusPill()
        pill.frame = CGRect(x: 0, y: 0, width: 200, height: 30)
        window.addSubview(pill)
        let glyph = pill.recursiveSubviews.compactMap { $0 as? StatusGlyph }.first
        XCTAssertNotNil(glyph)
        XCTAssertEqual(glyph?.isSpinning, false, "no banner: nothing to spin")
        pill.banner = .sending
        XCTAssertEqual(glyph?.isSpinning, true)
        pill.banner = .none
        XCTAssertEqual(glyph?.isSpinning, false)
        pill.removeFromSuperview()
    }

    /// The clock ticks at the rate of the fastest indicator on screen and
    /// stops with the last one.
    func testIndicatorClockFollowsItsClients() {
        final class Probe: UIView, IndicatorClockClient {
            let ticksPerFrame: Int
            var isClockPaused = false
            var shown: [Int] = []
            init(ticksPerFrame: Int) {
                self.ticksPerFrame = ticksPerFrame
                super.init(frame: CGRect(x: 0, y: 0, width: 10, height: 10))
            }
            required init?(coder: NSCoder) { fatalError() }
            func show(tick: Int) { shown.append(tick) }
        }
        let clock = IndicatorClock.shared
        let resting = clock.stride
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 320, height: 480))
        window.makeKeyAndVisible()
        let slow = Probe(ticksPerFrame: 2)
        window.addSubview(slow)
        clock.add(slow)
        XCTAssertEqual(slow.shown.count, 1, "a new client shows the current frame at once")
        XCTAssertTrue(clock.isRunning)
        XCTAssertLessThanOrEqual(clock.stride, 2)
        XCTAssertGreaterThan(clock.stride, 0)

        let fast = Probe(ticksPerFrame: 1)
        window.addSubview(fast)
        clock.add(fast)
        clock.fire()
        XCTAssertEqual(clock.stride, 1, "the next fire picks up the faster client")
        slow.shown.removeAll()
        fast.shown.removeAll()
        for _ in 0..<4 { clock.fire() }
        XCTAssertEqual(fast.shown.count, 4)
        XCTAssertEqual(slow.shown.count, 2, "a slower client skips the ticks between its frames")
        XCTAssertTrue(slow.shown.allSatisfy { $0.isMultiple(of: 2) })

        // A streaming row swaps its indicators without restarting the timer.
        clock.remove(fast)
        XCTAssertEqual(clock.stride, 1)
        XCTAssertTrue(clock.isRunning)
        clock.add(fast)
        clock.remove(fast)
        slow.shown.removeAll()
        fast.shown.removeAll()
        for _ in 0..<3 { clock.fire() }
        XCTAssertNotEqual(clock.stride, 1)
        XCTAssertEqual(slow.shown.count, 3, "alone, every timer fire is one of its frames")
        XCTAssertEqual(fast.shown, [])

        // Out of view the client gets no frames, and the clock only looks
        // now and then for it coming back.
        slow.frame.origin.y = 600
        slow.shown.removeAll()
        clock.fire()
        XCTAssertTrue(slow.shown.isEmpty)
        if resting == 0 { XCTAssertEqual(clock.stride, IndicatorClock.idleStride) }
        slow.frame.origin.y = 0
        clock.fire()
        XCTAssertEqual(slow.shown.count, 1)
        XCTAssertLessThanOrEqual(clock.stride, 2)
        clock.remove(slow)
        clock.fire()
        XCTAssertEqual(clock.stride, resting)
        if resting == 0 { XCTAssertFalse(clock.isRunning, "nothing looping: no timer") }
    }

    /// Every workspace revision re-selects the running children; rows (each
    /// with an animated glyph) are rebuilt only when the selection changes.
    func testRunningSubagentsCardKeepsRowsForAnEqualSelection() {
        let card = RunningSubagentsCard()
        let agents = [RunningSubagent(id: "a", taskTag: "t-1", title: "One", activity: nil, deviceName: nil, workingSinceMs: 0)]
        card.agents = agents
        let rows = card.recursiveSubviews.filter { $0 is UIControl }
        XCTAssertEqual(rows.count, 1)
        card.agents = agents
        XCTAssertTrue(card.recursiveSubviews.filter { $0 is UIControl }.first === rows.first, "an equal selection keeps the row")
        card.agents = agents + [RunningSubagent(id: "b", taskTag: nil, title: "Two", activity: nil, deviceName: nil, workingSinceMs: 0)]
        XCTAssertEqual(card.recursiveSubviews.filter { $0 is UIControl }.count, 2)
    }

    /// The follow spring runs only when the tail moved away from the
    /// viewport, and lands at once (no display link) in the background.
    func testFollowSpringRunsOnlyWhenTheTailMoves() {
        let engine = TranscriptView(text: TextEngine.shared, listener: FrameRelay(apply: {}))
        defer { engine.close() }
        let list = TranscriptListView(engine: engine)
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 393, height: 800))
        window.makeKeyAndVisible()
        list.frame = window.bounds
        window.addSubview(list)
        list.layoutIfNeeded()

        var entries = (0..<12).map { i in
            DebugEntry(id: "e\(i)", user: i.isMultiple(of: 2), text: String(repeating: "Paragraph \(i) of the transcript. ", count: 12), streaming: false)
        }
        /// Layout runs on the engine's thread: feed the entries, then wait
        /// for a frame at the list's width whose height moved.
        func layOut() -> LayoutFrame {
            let before = engine.frame().totalHeight()
            engine.setDebugEntries(entries: entries, working: false)
            let deadline = Date().addingTimeInterval(5)
            while Date() < deadline {
                let frame = engine.frame()
                if frame.rowCount() > 0, frame.width() > 0, frame.totalHeight() != before { return frame }
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            }
            XCTFail("no new frame")
            return engine.frame()
        }

        let first = layOut()
        list.apply(first)
        XCTAssertGreaterThan(list.contentSize.height, list.bounds.height * 2, "the fixture must scroll")
        XCTAssertFalse(list.isSpringRunning, "the first frame lands on the tail")
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)

        list.apply(first)
        XCTAssertFalse(list.isSpringRunning, "same height: nothing to glide to")

        entries[entries.count - 1].text += String(repeating: "\n\nMore of the reply.", count: 6)
        list.apply(layOut())
        XCTAssertTrue(list.isSpringRunning, "the tail moved: glide to it")
        XCTAssertGreaterThan(list.distanceFromBottom, 0.5)

        background()
        XCTAssertFalse(list.isSpringRunning, "backgrounded: landed, no display link")
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)

        foreground()
        entries[entries.count - 1].text += String(repeating: "\n\nAnd more.", count: 6)
        list.apply(layOut())
        XCTAssertTrue(list.isSpringRunning)
        list.removeFromSuperview()
        XCTAssertFalse(list.isSpringRunning, "off the window: landed")
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)
    }
}

private extension UIView {
    var recursiveSubviews: [UIView] { subviews + subviews.flatMap(\.recursiveSubviews) }
}
