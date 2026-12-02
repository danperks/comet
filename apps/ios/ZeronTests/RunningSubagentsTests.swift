import XCTest
@testable import Zeron

final class RunningSubagentsTests: XCTestCase {
    private func row(
        id: String,
        title: String,
        indicator: ChatIndicator,
        since: Int64?,
        archived: Bool = false,
        deviceId: String = "local",
        deviceName: String? = "This Mac",
        preview: String? = "You are a worker for Zeron, a Zeron Agent, on one task.",
        activity: String? = nil
    ) -> SessionRow {
        SessionRow(
            id: id, revision: 1, title: title, hasTitle: true, preview: preview, activity: activity,
            project: nil, deviceId: deviceId, deviceName: deviceName, deviceOnline: true,
            isCloud: false, harness: nil, harnessLabel: nil, model: nil, modelLabel: nil,
            reasoning: nil, branch: nil, cwd: nil, indicator: indicator, hostIndicator: indicator,
            workingSinceMs: since, lastActivityMs: since ?? 0, timeLabel: "now", createdAtMs: 0,
            unseen: false, archived: archived, pinned: false, sectionId: nil, pullRequest: nil,
            sendState: nil, parentChatId: "parent", delegated: false, waitingOn: [],
            waitingSinceMs: nil, childAsks: false, roomGen: 2,
            sleepUntilMs: nil, wokeAtMs: nil, waitsOnProcess: false,
            provider: nil, cursorUrl: nil, isCursorCloud: false
        )
    }

    func testSelectsRunningMostRecentFirst() {
        let rows = [
            row(id: "a", title: "t-1: older", indicator: .working, since: 1_000, activity: "editing files"),
            row(id: "b", title: "t-2: newer", indicator: .working, since: 5_000, deviceId: "other", deviceName: "Desk"),
            row(id: "c", title: "idle", indicator: .idle, since: nil),
            row(id: "d", title: "err", indicator: .errored, since: 9_000),
            row(id: "e", title: "done", indicator: .completed, since: nil),
            row(id: "f", title: "wait", indicator: .awaitingInput, since: 8_000),
            row(id: "g", title: "gone", indicator: .working, since: 9_000, archived: true),
        ]
        let selected = RunningSubagents.select(rows, parentIndicator: .idle, localDeviceId: "local")
        XCTAssertEqual(selected.map(\.id), ["b", "a"])
        XCTAssertEqual(selected[0].deviceName, "Desk")
        XCTAssertNil(selected[1].deviceName)
        XCTAssertEqual(selected[0].taskTag, "t-2")
        XCTAssertEqual(selected[0].title, "newer")
        XCTAssertEqual(selected[1].activity, "editing files")
    }

    /// The subline is the child's live work. The workspace preview is its
    /// brief until it replies, so it is never shown.
    func testActivityIsNeverThePrompt() {
        let briefed = row(id: "a", title: "t-1: fresh", indicator: .working, since: 1_000)
        let selected = RunningSubagents.select([briefed], parentIndicator: .idle, localDeviceId: "local")
        XCTAssertNil(selected[0].activity)
        XCTAssertFalse(RunningSubagents.subline(selected[0], nowMs: 2_000)?.contains("You are") ?? false)
        XCTAssertEqual(RunningSubagents.subline(selected[0], nowMs: 2_000), "Starting…")
        XCTAssertNil(RunningSubagents.subline(selected[0], nowMs: 1_000 + RunningSubagents.startingMs))

        let blank = row(id: "b", title: "t-2: blank", indicator: .working, since: 1_000, activity: "  \n")
        XCTAssertNil(RunningSubagents.select([blank], parentIndicator: .idle, localDeviceId: "local")[0].activity)

        let remote = RunningSubagent(id: "c", taskTag: nil, title: "Review", activity: "cargo test · compiling", deviceName: "Desk", workingSinceMs: 0)
        XCTAssertEqual(RunningSubagents.subline(remote, nowMs: 900_000), "cargo test · compiling · Desk")
        let quietRemote = RunningSubagent(id: "d", taskTag: nil, title: "Review", activity: nil, deviceName: "Desk", workingSinceMs: 0)
        XCTAssertEqual(RunningSubagents.subline(quietRemote, nowMs: 900_000), "Desk")
    }

    func testTaskTagAndElapsed() {
        XCTAssertEqual(RunningSubagents.splitTaskTag("t-69: Canvas C13: callout blocks").tag, "t-69")
        XCTAssertEqual(RunningSubagents.splitTaskTag("t-69: Canvas C13: callout blocks").title, "Canvas C13: callout blocks")
        XCTAssertEqual(RunningSubagents.splitTaskTag("t-7:Tight").title, "Tight")
        XCTAssertNil(RunningSubagents.splitTaskTag("Review PR 27 sev-2406-rca").tag)
        XCTAssertNil(RunningSubagents.splitTaskTag("t-3 no colon").tag)
        XCTAssertNil(RunningSubagents.splitTaskTag("t-: nope").tag)
        XCTAssertNil(RunningSubagents.splitTaskTag("t-3: ").tag)

        XCTAssertEqual(RunningSubagents.elapsed(sinceMs: 0, nowMs: 30_000), "<1m")
        XCTAssertEqual(RunningSubagents.elapsed(sinceMs: 0, nowMs: 120_000), "2m")
        XCTAssertEqual(RunningSubagents.elapsed(sinceMs: 0, nowMs: 3 * 3_600_000), "3h")
        XCTAssertEqual(RunningSubagents.elapsed(sinceMs: 0, nowMs: 72 * 3_600_000), "3d")
    }

    func testHiddenWhenNoneRunning() {
        let rows = [row(id: "a", title: "idle", indicator: .idle, since: nil, preview: nil)]
        XCTAssertTrue(RunningSubagents.select(rows, parentIndicator: .idle, localDeviceId: "local").isEmpty)
    }

    /// The parent's own working indicator owns the trailer while its turn
    /// runs; the card is for an idle parent with busy workers.
    func testHiddenWhileParentWorks() {
        let rows = [row(id: "a", title: "t-1: busy", indicator: .working, since: 1_000)]
        XCTAssertTrue(RunningSubagents.select(rows, parentIndicator: .working, localDeviceId: "local").isEmpty)
        XCTAssertEqual(RunningSubagents.select(rows, parentIndicator: .idle, localDeviceId: "local").map(\.id), ["a"])
        XCTAssertEqual(RunningSubagents.select(rows, parentIndicator: nil, localDeviceId: "local").map(\.id), ["a"])
    }

    @MainActor
    func testCardFillsAvailableWidthAndTruncatesTitles() {
        let width: CGFloat = 357
        let host = UIView(frame: CGRect(x: 0, y: 0, width: width, height: 400))
        let window = UIWindow(frame: host.frame)
        window.addSubview(host)
        window.makeKeyAndVisible()
        let card = RunningSubagentsCard()
        card.translatesAutoresizingMaskIntoConstraints = false
        card.agents = [
            RunningSubagent(id: "b", taskTag: "t-69", title: "Canvas C13: callout and toggle blocks, code highlighting and checklist syncing", activity: "Editing crates/ui/src/canvas/blocks.rs", deviceName: "Desk", workingSinceMs: 0),
            RunningSubagent(id: "c", taskTag: nil, title: "Review PR 27 sev-2406-rca", activity: nil, deviceName: nil, workingSinceMs: 80_000),
        ]
        card.nowMs = 90_000
        host.addSubview(card)
        let fill = card.widthAnchor.constraint(equalTo: host.widthAnchor)
        fill.priority = .defaultHigh
        NSLayoutConstraint.activate([
            card.leadingAnchor.constraint(greaterThanOrEqualTo: host.leadingAnchor),
            card.trailingAnchor.constraint(lessThanOrEqualTo: host.trailingAnchor),
            card.topAnchor.constraint(equalTo: host.topAnchor, constant: 8),
            fill,
        ])
        host.layoutIfNeeded()
        XCTAssertEqual(card.bounds.width, width, accuracy: 1)
        XCTAssertFalse(card.isHidden)
        XCTAssertEqual(card.layer.cornerRadius, RunningSubagentsCard.radius)
        // Two rows: one with a subline, one without, both inside the card.
        let rows = card.subviews.flatMap(\.subviews).flatMap(\.subviews).filter { $0 is UIControl }
        XCTAssertEqual(rows.count, 2)
        for row in rows {
            let frame = row.convert(row.bounds, to: card)
            XCTAssertGreaterThanOrEqual(frame.minX, 0)
            XCTAssertLessThanOrEqual(frame.maxX, card.bounds.width + 0.5)
            XCTAssertLessThanOrEqual(frame.maxY, card.bounds.height + 0.5)
            for label in row.recursiveSubviews.compactMap({ $0 as? UILabel }) where !label.isHidden {
                let inCard = label.convert(label.bounds, to: card)
                XCTAssertLessThanOrEqual(inCard.maxX, card.bounds.width - 8, "label clipped at the trailing edge: \(label.text ?? "")")
                XCTAssertGreaterThanOrEqual(inCard.minX, 8, "label clipped at the leading edge: \(label.text ?? "")")
            }
        }
        XCTAssertGreaterThan(card.bounds.height, 60)
        // Header plus two two-line rows: stays compact, nothing capsule-sized.
        XCTAssertLessThan(card.bounds.height, 132)
    }

    @MainActor
    func testColumnRectMatchesRustColumn() {
        let list = TranscriptListView(engine: TranscriptView(text: TextEngine.shared, listener: FrameRelay(apply: {})))
        list.frame = CGRect(x: 0, y: 0, width: 393, height: 800)
        list.layoutIfNeeded()
        let column = list.columnRect
        XCTAssertEqual(column.minX, 18, accuracy: 0.5)
        XCTAssertEqual(column.width, 393 - 36, accuracy: 0.5)
        list.frame = CGRect(x: 0, y: 0, width: 1024, height: 800)
        list.layoutIfNeeded()
        let wide = list.columnRect
        XCTAssertEqual(wide.width, 768, accuracy: 0.5)
        XCTAssertEqual(wide.minX, (1024 - 768) / 2, accuracy: 0.5)
    }
}

private extension UIView {
    var recursiveSubviews: [UIView] { subviews + subviews.flatMap(\.recursiveSubviews) }
}
