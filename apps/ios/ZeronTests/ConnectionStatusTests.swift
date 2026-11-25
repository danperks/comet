// The pill row's connection pill: which link it blames, and when it speaks.

import XCTest
@testable import Zeron

final class ConnectionStatusTests: XCTestCase {
    private func connectivity(_ state: ConnectivityState, failure: String? = nil) -> Connectivity {
        Connectivity(state: state, retryAtMs: nil, lastFailure: failure, degradedChats: [])
    }

    private func host(online: Bool) -> HostInfo {
        HostInfo(deviceId: "mac", name: "MacBook Pro", online: online, capabilities: HostCapabilities(
            messageQueue: true, queueActions: true, queueAttachments: true, cleanAttachmentText: true,
            queueEditLease: true, queuedAttachments: true, midTurnSteering: true, providerSwitch: true, nextTurnConfig: true))
    }

    private func room(connected: Bool = true, degraded: Bool = false) -> RoomState {
        RoomState(connected: connected, retryAtMs: nil, degraded: degraded)
    }

    private func status(_ c: Connectivity?, room r: RoomState? = nil, host h: HostInfo? = nil, degraded: Bool = false, cloud: Bool = false) -> ConnectionStatus? {
        ConnectionStatus.of(connectivity: c, room: r ?? room(), host: h ?? host(online: true), deliveryDegraded: degraded, isCloud: cloud)
    }

    func testConnectedIsADotWithoutWords() throws {
        let s = try XCTUnwrap(status(connectivity(.connected)))
        XCTAssertEqual(s.tone, .connected)
        XCTAssertNil(s.text)
        XCTAssertFalse(s.canReconnect)
        XCTAssertEqual(s.details.map { "\($0.name): \($0.state)" }, ["Sync: Connected", "MacBook Pro: Online", "This chat: Live"])
        XCTAssertNil(s.failure)
    }

    func testTheDemoHasNoPill() {
        XCTAssertNil(status(connectivity(.disabled)))
        XCTAssertNil(status(nil))
    }

    func testThePhoneOfflineWinsAndCannotRedial() throws {
        let s = try XCTUnwrap(status(connectivity(.offline, failure: "No network"), room: room(connected: false), host: host(online: false)))
        XCTAssertEqual(s.tone, .down)
        XCTAssertEqual(s.text, "Offline")
        XCTAssertFalse(s.canReconnect)
        XCTAssertEqual(s.failure, "No network")
        XCTAssertEqual(s.details.first?.state, "Phone offline")
    }

    func testReconnectingAndWeakAreGray() throws {
        XCTAssertEqual(status(connectivity(.reconnecting))?.tone, .weak)
        XCTAssertEqual(status(connectivity(.reconnecting))?.text, "Reconnecting…")
        let roomDown = try XCTUnwrap(status(connectivity(.connected), room: room(connected: false)))
        XCTAssertEqual(roomDown.tone, .weak)
        XCTAssertEqual(roomDown.text, "Reconnecting…")
        XCTAssertTrue(roomDown.canReconnect)
        XCTAssertEqual(status(connectivity(.connected), room: room(degraded: true))?.text, "Weak connection")
        XCTAssertEqual(status(connectivity(.connected), degraded: true)?.text, "Weak connection")
    }

    func testAnOfflineComputerIsRedButASleepingCloudMachineIsGray() {
        let mac = status(connectivity(.connected), host: host(online: false))
        XCTAssertEqual(mac?.tone, .down)
        XCTAssertEqual(mac?.text, "MacBook Pro offline")
        let cloud = status(connectivity(.connected), host: host(online: false), cloud: true)
        XCTAssertEqual(cloud?.tone, .weak)
        XCTAssertEqual(cloud?.text, "Machine asleep")
    }
}
