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

    @MainActor
    func testRetryNowWakesBackedOffFollowerImmediately() async throws {
        var attempts = 0
        var gone = 0
        let follow = HostFollow<Int>(
            method: "WatchSleeps",
            relay: { attempts += 1; return nil },
            onItem: { _ in },
            onGone: { gone += 1 }
        )
        // Safe while idle.
        follow.retryNow()
        XCTAssertEqual(attempts, 0)

        follow.start()
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(attempts, 1)
        XCTAssertEqual(gone, 1)

        // Backoff is at least 4s; retryNow() must wake immediately.
        let started = ContinuousClock.now
        follow.retryNow()
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertLessThan(ContinuousClock.now - started, .seconds(1))
        XCTAssertEqual(attempts, 2)
        XCTAssertEqual(gone, 2)

        // A second retryNow() also wakes immediately.
        follow.retryNow()
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(attempts, 3)
        XCTAssertEqual(gone, 3)

        follow.stop()
        // Safe after stop.
        follow.retryNow()
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(attempts, 3)
    }

    @MainActor
    func testRetryNowWhileStaleStreamClosesReconnectsWithoutBackoff() async throws {
        var opens = 0
        var items: [Int] = []
        var gone = 0
        var firstContinuation: AsyncThrowingStream<Int, Error>.Continuation?
        let follow = HostFollow<Int>(
            openStream: {
                opens += 1
                let (stream, continuation) = AsyncThrowingStream<Int, Error>.makeStream()
                if opens == 1 {
                    firstContinuation = continuation
                    continuation.yield(1)
                } else {
                    continuation.yield(2)
                }
                return stream
            },
            onItem: { items.append($0) },
            onGone: { gone += 1 }
        )

        follow.start()
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(opens, 1)
        XCTAssertEqual(items, [1])

        // Foreground fires retryNow() just before the stale link finishes closing.
        let started = ContinuousClock.now
        follow.retryNow()
        firstContinuation?.finish()
        try await Task.sleep(for: .milliseconds(100))

        XCTAssertLessThan(ContinuousClock.now - started, .seconds(1))
        XCTAssertEqual(opens, 2, "stale stream drop after retryNow() reconnects immediately")
        XCTAssertEqual(gone, 1)
        XCTAssertEqual(items, [1, 2])
        follow.stop()
    }
}
