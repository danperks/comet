// The phone's turn recovery: the core tracker through the FFI (the decisions
// themselves are tested in crates/client/src/turn_recovery.rs) and the line
// that paints them.

import UIKit
import XCTest
@testable import Zeron

final class TurnRecoveryTests: XCTestCase {
    func testADemoChatHasAQuietTrackerAndAnUnknownOneNone() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("turn-recovery-\(UUID().uuidString)")
        let config = CoreConfig(edgeUrl: "https://edge.invalid", dataDir: dir.path, deviceId: "ios-test",
                                deviceName: "Test", platform: "ios", appVersion: "0")
        let client = try CoreClient(config: config, credentials: .demo(options: AppModel.demoOptions()),
                                    listener: QuietListener())
        XCTAssertNil(client.turnRecovery(chatId: "no-such-chat"))
        let chat = try XCTUnwrap(client.workspace().front.recent.first?.id)
        let tracker = try XCTUnwrap(client.turnRecovery(chatId: chat))
        let view = tracker.poll(draft: "", boxEmpty: true)
        XCTAssertNil(view.handBack)
        XCTAssertNil(view.recheckAfterMs)
        client.shutdown()
        try? FileManager.default.removeItem(at: dir)
    }

    @MainActor
    func testTheLineShowsContinueOnlyWhenOffered() {
        let line = TurnRecoveryLine()
        line.set(caption: "Stopped.", offerContinue: true)
        XCTAssertEqual(line.captionText, "Stopped.")
        XCTAssertTrue(line.offersContinue)
        line.set(caption: "No reply came back, so your message is in the box again.", offerContinue: false)
        XCTAssertFalse(line.offersContinue)
    }
}

private final class QuietListener: ClientListener, @unchecked Sendable {
    func onEvent(event: ClientEvent) {}
}
