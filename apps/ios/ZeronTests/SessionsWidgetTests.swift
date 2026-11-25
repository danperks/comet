import XCTest
@testable import Zeron

final class SessionsWidgetSnapshotTests: XCTestCase {
    private func session(_ id: String, _ status: SessionsWidgetSnapshot.Status, at seconds: TimeInterval) -> SessionsWidgetSnapshot.Session {
        .init(id: id, title: "Chat \(id)", initial: "Z", colorIndex: 1, status: status,
              updatedAt: Date(timeIntervalSince1970: seconds))
    }

    func testRanksWhatNeedsTheUserFirstThenRecency() {
        let snapshot = SessionsWidgetSnapshot.make([
            session("idle-new", .idle, at: 900),
            session("done", .done, at: 500),
            session("working-old", .working, at: 100),
            session("working-new", .working, at: 300),
            session("awaiting", .awaiting, at: 10),
            session("errored", .errored, at: 800),
        ])
        XCTAssertEqual(
            snapshot.sessions.map(\.id),
            ["awaiting", "working-new", "working-old", "done", "errored", "idle-new"]
        )
        XCTAssertEqual(snapshot.liveCount, 3)
        XCTAssertEqual(snapshot.awaitingCount, 1)
    }

    /// The counts cover everything passed in; the rows stop at what the
    /// largest widget draws. A chat listed twice (pinned and in a section)
    /// counts once.
    func testCapsRowsButCountsEverythingOnce() {
        let many = (0..<10).map { session("w\($0)", .working, at: TimeInterval($0)) }
        let snapshot = SessionsWidgetSnapshot.make(many + [many[0]])
        XCTAssertEqual(snapshot.sessions.count, SessionsWidgetSnapshot.limit)
        XCTAssertEqual(snapshot.sessions.first?.id, "w9")
        XCTAssertEqual(snapshot.liveCount, 10)
        XCTAssertTrue(SessionsWidgetSnapshot.make([]).sessions.isEmpty)
    }

    func testStatusCopy() {
        XCTAssertEqual(SessionsWidgetSnapshot.Status.awaiting.title, "Needs a reply")
        XCTAssertEqual(SessionsWidgetSnapshot.Status.working.title, "Working")
        XCTAssertEqual(SessionsWidgetSnapshot.Status.done.title, "Done")
        XCTAssertNil(SessionsWidgetSnapshot.Status.idle.title)
    }

    func testStoreRoundTripsAndClears() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("SessionsWidgetTests-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let store = SessionsWidgetStore(directory: dir)
        XCTAssertNil(store.load())

        let snapshot = SessionsWidgetSnapshot.make([session("a", .awaiting, at: 1_700_000_000.5)])
        XCTAssertTrue(store.save(snapshot))
        XCTAssertEqual(store.load(), snapshot)

        store.clear()
        XCTAssertNil(store.load())
    }

    /// Unsigned builds have no App Group: the store is off rather than
    /// writing somewhere the extension can't read.
    func testStoreWithoutAContainerIsInert() {
        let store = SessionsWidgetStore(directory: nil)
        XCTAssertNil(store.fileURL)
        XCTAssertFalse(store.save(SessionsWidgetSnapshot.make([])))
        XCTAssertNil(store.load())
        store.clear()
    }

    func testSharedStoreUsesTheAppGroupContainer() throws {
        guard let container = ZeronAppGroup.containerURL else {
            throw XCTSkip("No App Group container (unsigned build)")
        }
        XCTAssertEqual(SessionsWidgetStore.shared.directory, container)
    }

    /// The app's view model maps onto a widget row: project-less sessions read
    /// "H" like the app's lists, and the title is capped.
    func testWidgetSessionFromTheAppsRow() {
        var vm = SessionRowVM(
            id: "chat-1", title: String(repeating: "t", count: 200), projectName: "zeron",
            hasProject: true, colorIndex: 4, harness: "codex", branch: nil, pr: nil, prNumber: nil,
            status: .completed, timeLabel: "now", unseen: true, pinned: false, sendFailed: false
        )
        let row = WidgetCoordinator.widgetSession(vm, lastActivityMs: 1_700_000_000_000)
        XCTAssertEqual(row.initial, "Z")
        XCTAssertEqual(row.colorIndex, 4)
        XCTAssertEqual(row.status, .done)
        XCTAssertEqual(row.title.count, 120)
        XCTAssertEqual(row.updatedAt, Date(timeIntervalSince1970: 1_700_000_000))

        vm.hasProject = false
        vm.projectName = "Studio Mac"
        vm.status = .awaiting
        XCTAssertEqual(WidgetCoordinator.widgetSession(vm, lastActivityMs: 0).initial, "H")
        XCTAssertEqual(WidgetCoordinator.widgetSession(vm, lastActivityMs: 0).status, .awaiting)
    }

    // MARK: Reload gating

    private let t0 = Date(timeIntervalSince1970: 1_700_000_000)

    /// A fleet's heartbeats move `lastActivityMs` every few seconds; the
    /// widget shows a relative time it ages itself, so those wait for the
    /// window. Anything it draws differently goes out at once.
    func testTimestampOnlyChangesCoalesceAndVisibleOnesWriteNow() {
        var gate = WidgetReloadGate()
        let first = SessionsWidgetSnapshot.make([session("a", .working, at: 100), session("b", .working, at: 50)])
        XCTAssertEqual(gate.decide(first, now: t0), .write)
        XCTAssertEqual(gate.decide(first, now: t0.addingTimeInterval(5)), .skip, "identical snapshots don't touch the store")

        // Heartbeat: b's timestamp moves, and it now sorts above a.
        let beat = SessionsWidgetSnapshot.make([session("a", .working, at: 100), session("b", .working, at: 120)])
        XCTAssertEqual(gate.decide(beat, now: t0.addingTimeInterval(10)), .defer(WidgetReloadGate.window - 10))
        XCTAssertEqual(gate.written, first, "a deferred snapshot is not recorded as written")
        XCTAssertEqual(gate.decide(beat, now: t0.addingTimeInterval(WidgetReloadGate.window)), .write)

        // Status transition: immediate, no matter how recent the last write.
        let done = SessionsWidgetSnapshot.make([session("a", .done, at: 100), session("b", .working, at: 120)])
        XCTAssertEqual(gate.decide(done, now: t0.addingTimeInterval(WidgetReloadGate.window + 1)), .write)
        // So are a new chat, a retitled one, and a count change.
        let added = SessionsWidgetSnapshot.make([session("a", .done, at: 100), session("b", .working, at: 120), session("c", .idle, at: 1)])
        XCTAssertEqual(gate.decide(added, now: t0.addingTimeInterval(WidgetReloadGate.window + 2)), .write)
        var retitled = added
        retitled.sessions[0].title = "Renamed"
        XCTAssertEqual(gate.decide(retitled, now: t0.addingTimeInterval(WidgetReloadGate.window + 3)), .write)
        var counted = retitled
        counted.liveCount += 1
        XCTAssertEqual(gate.decide(counted, now: t0.addingTimeInterval(WidgetReloadGate.window + 4)), .write)
    }

    /// Leaving the app flushes a pending timestamp refresh: the home screen
    /// is what the user sees next.
    func testBackgroundingForcesAPendingTimestampWrite() {
        var gate = WidgetReloadGate()
        let first = SessionsWidgetSnapshot.make([session("a", .working, at: 100)])
        XCTAssertEqual(gate.decide(first, now: t0), .write)
        let beat = SessionsWidgetSnapshot.make([session("a", .working, at: 130)])
        XCTAssertEqual(gate.decide(beat, now: t0.addingTimeInterval(1)), .defer(WidgetReloadGate.window - 1))
        XCTAssertEqual(gate.decide(beat, now: t0.addingTimeInterval(2), force: true), .write)
        XCTAssertEqual(gate.decide(beat, now: t0.addingTimeInterval(3), force: true), .skip, "nothing new to force")
    }
}

final class ZeronQuickActionTests: XCTestCase {
    private var defaults: UserDefaults!
    private let suite = "ZeronQuickActionTests"

    override func setUp() {
        defaults = UserDefaults(suiteName: suite)
        defaults.removePersistentDomain(forName: suite)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
    }

    func testStoreThenConsumeOnce() {
        XCTAssertNil(ZeronQuickAction.consume(from: defaults))
        ZeronQuickAction.liveSession.store(in: defaults)
        XCTAssertEqual(defaults.string(forKey: "zeronQuickAction"), "liveSession")
        XCTAssertEqual(ZeronQuickAction.consume(from: defaults), .liveSession)
        XCTAssertNil(ZeronQuickAction.consume(from: defaults))
    }

    /// Actions this build doesn't know (e.g. an older build's scan) are
    /// dropped, not misread.
    func testUnknownActionsAreDropped() {
        defaults.set("scan", forKey: ZeronQuickAction.defaultsKey)
        XCTAssertNil(ZeronQuickAction.consume(from: defaults))
        XCTAssertNil(defaults.string(forKey: ZeronQuickAction.defaultsKey))
    }

    func testStorePostsForAnInProcessIntent() {
        let posted = expectation(forNotification: ZeronQuickAction.posted, object: nil)
        ZeronQuickAction.newChat.store(in: defaults)
        wait(for: [posted], timeout: 1)
        XCTAssertEqual(ZeronQuickAction.consume(from: defaults), .newChat)
    }
}
