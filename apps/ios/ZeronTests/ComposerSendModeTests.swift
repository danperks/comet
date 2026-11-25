import XCTest
@testable import Zeron

/// The primary tap never touches a live turn: idle it sends, working it
/// queues. Steer and Send now (interrupt) are explicit long-press choices;
/// a queued row's own Send button is Send now.
final class ComposerSendModeTests: XCTestCase {
    /// Dan (2026-11-05, clarified 11-07): the send button *inside the queue*
    /// interrupts and runs that row; the big composer button queues.
    func testQueueRowSendInterruptsAndRuns() {
        XCTAssertEqual(ComposerDelivery.queueRowSend, .interrupt)
        XCTAssertNotEqual(ComposerDelivery.queueRowSend, .steer)
    }

    func testPrimaryTapQueuesWhileWorking() {
        XCTAssertEqual(ComposerDelivery.primary(action: .queue), .queue)
        XCTAssertEqual(ComposerDelivery.primary(action: .send), .queue)
        XCTAssertNil(ComposerDelivery.primary(action: .stop))
    }

    /// Regression: 4ee64056e made the tap interrupt (stop + run now), so a
    /// message sent mid-turn landed immediately instead of in the queue.
    func testSendWhileWorkingLandsInQueueAndKeepsTurnRunning() {
        let source = RecordingSource()
        source.chrome.running = true
        let mode = ComposerDelivery.primary(action: .queue)
        XCTAssertEqual(mode, .queue)
        XCTAssertTrue(source.send(text: "later", images: [], mode: mode!))
        XCTAssertEqual(source.modes, [.queue])
        XCTAssertEqual(source.chrome.queue.map(\.text), ["later"])
        XCTAssertTrue(source.chrome.running)
    }

    func testExplicitSteerAndInterruptStayAvailable() {
        let source = RecordingSource()
        source.chrome.running = true
        XCTAssertTrue(source.send(text: "steer", images: [], mode: .steer))
        XCTAssertTrue(source.send(text: "now", images: [], mode: .interrupt))
        XCTAssertEqual(source.modes, [.steer, .interrupt])
        XCTAssertTrue(source.chrome.queue.isEmpty)
    }
}

private final class RecordingSource: SessionSource {
    var chrome = SessionChrome()
    var onChange: (() -> Void)?
    var modes: [DeliveryMode] = []
    func attach(_ engine: TranscriptView) {}
    func detach() {}
    func reattach() {}
    func send(text: String, images: [StagedImage], mode: DeliveryMode) -> Bool {
        modes.append(mode)
        if mode == .queue, chrome.running {
            chrome.queue.append(.init(id: "q", text: text, thumbnail: nil, gate: nil))
        }
        return true
    }
    func stop() {}
    func answer(requestId: String, answers: [(questionId: String, labels: [String])]) {}
    func queueAction(_ id: String, _ action: QueueAction) {}
    func retryDelivery() {}
    func beginEdit(_ id: String) async -> String? { nil }
    func finishEdit(text: String?) async {}
    func chipMenu(_ id: String) -> UIMenu? { nil }
    func modelPicker() -> UIViewController? { nil }
    func signInTarget() -> AgentAccountsViewController.Target? { nil }
    func loadImage(_ reference: String, into view: UIImageView) {}
    func image(_ reference: String) async -> UIImage? { nil }
    func searchFiles(_ query: String) async -> [FileMatch] { [] }
}
