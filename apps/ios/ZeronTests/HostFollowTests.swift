// The shared host-stream follower: its retry cadence, and the session-scoped
// lifetime features attach with.

import UIKit
import XCTest
@testable import Zeron

final class HostFollowTests: XCTestCase {
    func testAHostWithoutTheMethodIsAskedRarely() {
        XCTAssertEqual(HostFollow<Int>.retryDelay(after: RelayError.rpc("unknown method: WatchSleeps"), attempt: 1), .seconds(60))
        XCTAssertEqual(HostFollow<Int>.retryDelay(after: RelayError.hostOffline, attempt: 1), .seconds(4))
        XCTAssertEqual(HostFollow<Int>.retryDelay(after: RelayError.notConnected, attempt: 2), .seconds(8))
        XCTAssertEqual(HostFollow<Int>.retryDelay(after: nil, attempt: 9), .seconds(30))
    }

    @MainActor
    func testAKeptObjectLivesExactlyAsLongAsItsScreen() {
        final class Probe {}
        weak var probe: Probe?
        var owner: UIViewController? = UIViewController()
        autoreleasepool {
            let p = Probe()
            probe = p
            ZeronSessionHooks.keep(p, aliveWith: owner!)
        }
        XCTAssertNotNil(probe)
        owner = nil
        XCTAssertNil(probe)
    }

    @MainActor
    func testAFollowWithNoHostNeverCallsItsItemHandler() async throws {
        var items = 0
        var gone = 0
        let follow = HostFollow<Int>(method: "WatchSleeps", relay: { nil }, onItem: { _ in items += 1 }, onGone: { gone += 1 })
        follow.start()
        XCTAssertTrue(follow.isRunning)
        try await Task.sleep(for: .milliseconds(50))
        follow.stop()
        XCTAssertFalse(follow.isRunning)
        XCTAssertEqual(items, 0)
        XCTAssertEqual(gone, 1, "a chat with no reachable host shows nothing")
    }
}
