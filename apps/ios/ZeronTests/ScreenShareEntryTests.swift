// Where the screen viewer starts on the Rust-core app: signalling through the
// host bridge, the macOS-only gate, and the session's display button.

import UIKit
import XCTest
@testable import Zeron

final class ScreenShareEntryTests: XCTestCase {
    @MainActor
    func testNoAccountMeansNoSignallingAndNoScreen() {
        let app = AppModel()
        XCTAssertNil(app.screenSignalling(for: "mac"))
        XCTAssertFalse(app.canShowScreen(of: "mac"))
    }

    func testTheDemoHostAnswersTheScreenMethodsAsUnknown() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("screen-\(UUID().uuidString)")
        let config = CoreConfig(edgeUrl: "https://edge.invalid", dataDir: dir.path, deviceId: "ios-test",
                                deviceName: "Test", platform: "ios", appVersion: "0")
        let client = try CoreClient(config: config, credentials: .demo(options: AppModel.demoOptions()),
                                    listener: SilentListener())
        defer { client.shutdown(); try? FileManager.default.removeItem(at: dir) }
        let signalling = ScreenSignalling(relay: HostRelay(client: client, deviceId: "mac"))
        let capability = await signalling.capability()
        XCTAssertNil(capability)
        do {
            _ = try await signalling.startScreen(preview: false, displayId: nil)
            XCTFail("the demo has no host")
        } catch {
            XCTAssertEqual(ScreenShareFailure(message: error.localizedDescription), .unsupported)
        }
    }

    @MainActor
    func testTheDisplayButtonOpensTheViewerOrPictureInPicture() {
        let button = ScreenShareButton()
        var opened: [Bool] = []
        button.onOpen = { opened.append($0) }
        button.deviceId = "mac"
        XCTAssertTrue(button.accessibilityActivate())
        _ = button.accessibilityCustomActions?.first?.actionHandler?(UIAccessibilityCustomAction(name: "x") { _ in true })
        XCTAssertEqual(opened, [false, true])
        XCTAssertFalse(button.isShowingLaunchSurface, "no share is launching")
    }

    @MainActor
    func testTheViewerHostDisablesTheVerticalBar() {
        let session = ScreenShareSession(deviceId: "mac", model: AppModel(), preview: true)
        let host = ScreenViewerHost(session: session)
        XCTAssertEqual(host.modalPresentationStyle, .fullScreen)
        XCTAssertTrue(host.prefersStatusBarHidden)
        XCTAssertTrue(host.prefersHomeIndicatorAutoHidden)
        if #available(iOS 27.1, *) {
            XCTAssertEqual(host.preferredVerticalBarBehavior, .disabled)
        }
    }
}

private final class SilentListener: ClientListener, @unchecked Sendable {
    func onEvent(event: ClientEvent) {}
}
