import XCTest
@testable import Zeron

/// Off-screen layout shifts (synced history, resolved PR marks, visuals
/// measuring, inset changes) keep the visible rows stationary instead of
/// jumping and bouncing back via the follow spring.
@MainActor
final class TranscriptScrollStabilityTests: XCTestCase {
    private func makeList(height: CGFloat = 600) -> (TranscriptView, TranscriptListView, UIWindow) {
        let engine = TranscriptView(text: TextEngine.shared, listener: FrameRelay(apply: {}))
        let list = TranscriptListView(engine: engine)
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 393, height: height))
        window.makeKeyAndVisible()
        list.frame = window.bounds
        window.addSubview(list)
        list.layoutIfNeeded()
        return (engine, list, window)
    }

    private func layOut(_ engine: TranscriptView, entries: [DebugEntry]) -> LayoutFrame {
        let before = engine.frame().revision()
        engine.setDebugEntries(entries: entries, working: false)
        let deadline = Date().addingTimeInterval(5)
        while Date() < deadline {
            let frame = engine.frame()
            if frame.revision() != before, frame.rowCount() > 0, frame.width() > 0 { return frame }
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        XCTFail("no new frame")
        return engine.frame()
    }

    private func screenY(ofKey key: UInt64, in list: TranscriptListView, frame: LayoutFrame) -> CGFloat? {
        guard let i = frame.indexOf(key: key), let p = frame.placement(index: i) else { return nil }
        return CGFloat(p.y) - list.contentOffset.y
    }

    func testOffscreenGrowthAndShrinkAboveViewportDoNotBounceWhileFollowing() {
        let (engine, list, _window) = makeList()
        defer { engine.close() }

        var entries = (0..<14).map { i in
            DebugEntry(
                id: "e\(i)",
                user: i.isMultiple(of: 2),
                text: String(repeating: "Message \(i) body text. ", count: 14),
                streaming: false
            )
        }

        let first = layOut(engine, entries: entries)
        list.apply(first)
        XCTAssertGreaterThan(list.contentSize.height, list.bounds.height * 2, "fixture must scroll")
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)
        XCTAssertFalse(list.isSpringRunning)

        let tailKey = first.placement(index: first.rowCount() - 1)!.key
        let initialTailScreenY = screenY(ofKey: tailKey, in: list, frame: first)!

        // An earlier off-screen message grows: visible rows must stay locked in
        // place on screen with no follow spring.
        entries[1].text += String(repeating: "\n\nExtra off-screen paragraph.", count: 8)
        let grown = layOut(engine, entries: entries)
        XCTAssertGreaterThan(grown.totalHeight(), first.totalHeight() + 100)
        list.apply(grown)
        XCTAssertFalse(list.isSpringRunning, "off-screen growth above viewport must not start follow spring")
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)
        XCTAssertEqual(screenY(ofKey: tailKey, in: list, frame: grown)!, initialTailScreenY, accuracy: 0.5)

        // An earlier off-screen message shrinks: visible rows must still stay locked.
        entries[1].text = "Short."
        let shrunk = layOut(engine, entries: entries)
        XCTAssertLessThan(shrunk.totalHeight(), grown.totalHeight() - 100)
        list.apply(shrunk)
        XCTAssertFalse(list.isSpringRunning, "off-screen shrink above viewport must not start follow spring")
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)
        XCTAssertEqual(screenY(ofKey: tailKey, in: list, frame: shrunk)!, initialTailScreenY, accuracy: 0.5)

        // Prepended history before the first message: visible rows stay locked.
        let prepended = [
            DebugEntry(id: "older-0", user: true, text: String(repeating: "Older synced message. ", count: 20), streaming: false),
            DebugEntry(id: "older-1", user: false, text: String(repeating: "Older synced reply. ", count: 20), streaming: false),
        ] + entries
        let synced = layOut(engine, entries: prepended)
        list.apply(synced)
        XCTAssertFalse(list.isSpringRunning, "prepended history above viewport must not start follow spring")
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)
        XCTAssertEqual(screenY(ofKey: tailKey, in: list, frame: synced)!, initialTailScreenY, accuracy: 0.5)
    }

    func testSimultaneousOffscreenShiftAndTailGrowthOnlySpringsForTail() {
        let (engine, list, _window) = makeList()
        defer { engine.close() }

        var entries = (0..<14).map { i in
            DebugEntry(
                id: "e\(i)",
                user: i.isMultiple(of: 2),
                text: String(repeating: "Message \(i) body text. ", count: 14),
                streaming: false
            )
        }
        let first = layOut(engine, entries: entries)
        list.apply(first)
        let tailKey = first.placement(index: first.rowCount() - 1)!.key
        let initialTailScreenY = screenY(ofKey: tailKey, in: list, frame: first)!

        // Both an off-screen message AND the tail grow in the same frame.
        entries[0].text += String(repeating: "\n\nOff-screen growth.", count: 10)
        entries[entries.count - 1].text += "\n\nOne new streamed line at the tail."
        let next = layOut(engine, entries: entries)
        list.apply(next)

        // The existing tail row's top stays at the exact same screen Y while
        // the follow spring glides only for the new tail height.
        XCTAssertEqual(screenY(ofKey: tailKey, in: list, frame: next)!, initialTailScreenY, accuracy: 0.5)
        XCTAssertTrue(list.isSpringRunning, "tail growth still glides smoothly")
        XCTAssertGreaterThan(list.distanceFromBottom, 0.5)
        XCTAssertLessThan(list.distanceFromBottom, 100, "distance is only the tail delta, not the off-screen shift")
    }

    func testHiddenListLandsImmediatelyWithoutSpring() {
        let (engine, list, _window) = makeList()
        defer { engine.close() }

        var entries = (0..<12).map { i in
            DebugEntry(id: "e\(i)", user: i.isMultiple(of: 2), text: String(repeating: "Message \(i). ", count: 14), streaming: false)
        }
        list.alpha = 0
        list.apply(layOut(engine, entries: entries))

        entries.append(DebugEntry(id: "e12", user: false, text: String(repeating: "Arrived while hidden. ", count: 14), streaming: false))
        list.apply(layOut(engine, entries: entries))

        XCTAssertFalse(list.isSpringRunning, "hidden list during push transition must not start display link")
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)
    }

    func testInsetChangeWhileFollowingKeepsTailPinned() {
        let (engine, list, _window) = makeList()
        defer { engine.close() }

        let entries = (0..<12).map { i in
            DebugEntry(id: "e\(i)", user: i.isMultiple(of: 2), text: String(repeating: "Message \(i). ", count: 14), streaming: false)
        }
        list.apply(layOut(engine, entries: entries))
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)

        // Simulates safe-area / composer-bar inset settling after the first frame.
        list.contentInset.bottom = 96
        list.layoutIfNeeded()
        XCTAssertEqual(list.distanceFromBottom, 0, accuracy: 0.5)
        XCTAssertFalse(list.isSpringRunning)
    }

    func testScrolledUpShrinkNearTopClampsToMinOffset() {
        let (engine, list, _window) = makeList()
        defer { engine.close() }

        var entries = [
            DebugEntry(
                id: "e0",
                user: false,
                text: String(repeating: "Long opening paragraph that straddles the top edge. ", count: 16),
                streaming: false
            ),
        ] + (1..<12).map { i in
            DebugEntry(
                id: "e\(i)",
                user: i.isMultiple(of: 2),
                text: String(repeating: "Message \(i) body text. ", count: 14),
                streaming: false
            )
        }

        let first = layOut(engine, entries: entries)
        list.apply(first)

        // Scroll near the top so e0 straddles visibleTop and e1 is anchored inside the viewport.
        list.releaseFollow()
        let secondRowY = CGFloat(first.placement(index: 1)!.y)
        XCTAssertGreaterThan(secondRowY, 150)
        list.contentOffset.y = 40
        list.layoutIfNeeded()

        // Shrink e0 by more than the scrolled-off 40pt: contentOffset must clamp
        // at -adjustedContentInset.top instead of landing in negative overscroll.
        entries[0].text = "Short."
        let shrunk = layOut(engine, entries: entries)
        list.apply(shrunk)
        let minY = -list.adjustedContentInset.top
        XCTAssertEqual(list.contentOffset.y, minY, accuracy: 0.5)
        XCTAssertFalse(list.isSpringRunning)
    }
}
