// Agent pings as local notifications: what a ping posts (shaped like
// upstream's session pushes), and the core watch through the FFI (the relay row's filtering and dedupe
// are tested in crates/client/src/client/agent_notify.rs).

import UserNotifications
import XCTest
@testable import Zeron

final class AgentNotifyTests: XCTestCase {
    private func ping(high: Bool = true, chatId: String? = "chat-1") -> AgentPing {
        AgentPing(key: "dev-mac#3#1787250600000", title: "Blocked", body: "VPN down",
                  highUrgency: high, chatId: chatId)
    }

    @MainActor
    func testAPingPostsItsTitleBodyAndChat() {
        let request = AgentNotifyCenter.request(for: ping())
        XCTAssertEqual(request.identifier, "chat-1", "one per chat, like the edge's apns-collapse-id")
        XCTAssertNil(request.trigger, "delivered now")
        XCTAssertEqual(request.content.title, "Blocked")
        XCTAssertEqual(request.content.body, "VPN down")
        XCTAssertNotNil(request.content.sound, "high urgency plays the sound")
        XCTAssertEqual(request.content.threadIdentifier, "chat-1")
        XCTAssertEqual(request.content.userInfo["chatId"] as? String, "chat-1", "upstream's tap routing key")
        XCTAssertEqual(request.content.userInfo["category"] as? String, AgentNotifyCenter.category)

        let quiet = AgentNotifyCenter.request(for: ping(high: false, chatId: nil))
        XCTAssertEqual(quiet.identifier, "agent-notify-dev-mac#3#1787250600000")
        XCTAssertNil(quiet.content.sound)
        XCTAssertNil(quiet.content.userInfo["chatId"])
        XCTAssertEqual(quiet.content.userInfo["category"] as? String, AgentNotifyCenter.category)
    }

    @MainActor
    func testItStandsInFrontOfUpstreamsDelegate() {
        let center = UNUserNotificationCenter.current()
        let previous = center.delegate
        defer { center.delegate = previous }
        center.delegate = PushNotifications.shared
        AgentNotifyCenter.shared.install()
        AgentNotifyCenter.shared.install()
        XCTAssertTrue(center.delegate === AgentNotifyCenter.shared)
        XCTAssertTrue(AgentNotifyCenter.shared.upstream === PushNotifications.shared,
                      "a second install keeps upstream's delegate to forward to")
    }

    /// The demo core has no relay row: the watch runs quietly and cancels.
    func testTheCoreWatchRunsAndCancelsThroughTheFFI() throws {
        final class Sink: AgentPingSink, @unchecked Sendable {
            var pings: [AgentPing] = []
            func onPing(ping: AgentPing) { pings.append(ping) }
        }
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("agent-notify-\(UUID().uuidString)")
        let config = CoreConfig(edgeUrl: "https://edge.invalid", dataDir: dir.path, deviceId: "ios-test",
                                deviceName: "Test", platform: "ios", appVersion: "0")
        let client = try CoreClient(config: config, credentials: .demo(options: AppModel.demoOptions()),
                                    listener: NullListener())
        let sink = Sink()
        let watch = client.watchAgentPings(lastShownKey: nil, sink: sink)
        Thread.sleep(forTimeInterval: 1.2)
        watch.cancel()
        XCTAssertTrue(sink.pings.isEmpty)
        client.shutdown()
        try? FileManager.default.removeItem(at: dir)
    }
}

private final class NullListener: ClientListener, @unchecked Sendable {
    func onEvent(event: ClientEvent) {}
}
