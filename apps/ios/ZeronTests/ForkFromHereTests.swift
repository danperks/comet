import UIKit
import XCTest
@testable import Zeron

@MainActor
final class ForkFromHereTests: XCTestCase {
    private func layOut(_ engine: TranscriptView, entries: [DebugEntry], working: Bool) -> LayoutFrame {
        let before = engine.frame().revision()
        engine.setDebugEntries(entries: entries, working: working)
        let deadline = Date().addingTimeInterval(5)
        while Date() < deadline {
            let frame = engine.frame()
            if frame.revision() != before, frame.rowCount() > 0, frame.width() > 0 { return frame }
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        XCTFail("no new frame")
        return engine.frame()
    }

    func testForkMenuActionStates() {
        XCTAssertNil(TranscriptListView.forkMenuAction(for: nil, onFork: { _ in }))
        XCTAssertNil(TranscriptListView.forkMenuAction(for: .available(entryId: "a1"), onFork: nil))

        let enabled = TranscriptListView.forkMenuAction(for: .available(entryId: "a1"), onFork: { _ in })
        XCTAssertEqual(enabled?.title, "Fork from Here")
        XCTAssertNil(enabled?.subtitle)
        XCTAssertFalse(enabled?.attributes.contains(.disabled) ?? true)

        let streaming = TranscriptListView.forkMenuAction(for: .streaming, onFork: { _ in })
        XCTAssertEqual(streaming?.title, "Fork from Here")
        XCTAssertEqual(streaming?.subtitle, "Once the reply has finished")
        XCTAssertTrue(streaming?.attributes.contains(.disabled) ?? false)
    }

    func testFrameForkStateMatchesMessageRoleAndStatus() {
        let engine = TranscriptView(text: TextEngine.shared, listener: FrameRelay(apply: {}))
        let list = TranscriptListView(engine: engine)
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 393, height: 600))
        window.makeKeyAndVisible()
        list.frame = window.bounds
        window.addSubview(list)
        list.layoutIfNeeded()
        defer { engine.close() }

        let entries = [
            DebugEntry(id: "u0", user: true, text: "Question", streaming: false),
            DebugEntry(id: "a0", user: false, text: "Done reply", streaming: false),
            DebugEntry(id: "a1", user: false, text: "Streaming reply", streaming: true),
        ]
        let frame = layOut(engine, entries: entries, working: true)
        XCTAssertNil(frame.forkState(index: frame.indexOfEntry(entryId: "u0")!))
        XCTAssertEqual(frame.forkState(index: frame.indexOfEntry(entryId: "a0")!), .available(entryId: "a0"))
        XCTAssertEqual(frame.forkState(index: frame.indexOfEntry(entryId: "a1")!), .streaming)
        XCTAssertNil(frame.forkState(index: frame.rowCount() - 1))
    }
}
