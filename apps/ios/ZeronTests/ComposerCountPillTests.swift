import XCTest
@testable import Zeron

final class ComposerCountPillTests: XCTestCase {
    private func slack(_ n: Int) -> [SlackPill] {
        (0..<n).map { i in
            SlackPill(url: "https://acme.slack.com/archives/C0123/p170000000000000\(i)", label: "#eng \(i)", accessibilityLabel: "Slack thread \(i)", pending: false, postedAtMs: UInt64(1_700_000_000_000 + i * 60_000))
        }
    }

    private func pr(_ n: Int, state: PullRequestState = .open) -> PullRequest {
        PullRequest(provider: "github.com/acme/app", number: UInt64(n), title: "Change \(n)", url: "https://github.com/acme/app/pull/\(n)", state: state, baseRef: "main", headRef: "branch", postedAtMs: 1_700_000_000_000)
    }

    func testSlackCountPillAndRows() {
        let threads = slack(3)
        XCTAssertEqual(ComposerCountPills.slackLabel(threads.count), "3 Slack threads")
        let opened = expectation(description: "open")
        let rows = ComposerCountPills.slackRows(threads) { url in
            XCTAssertEqual(url, threads[1].url)
            let parsed = URL(string: url)!
            XCTAssertEqual(
                SlackPermalink.handoff(for: parsed),
                .slackApp(targets: [.universalLink(parsed)], fallback: parsed)
            )
            opened.fulfill()
        }
        XCTAssertEqual(rows.count, 3)
        XCTAssertEqual(rows[0].title, "#eng 0")
        rows[1].open()
        wait(for: [opened], timeout: 1)
    }

    func testOneSlackThreadStillACount() {
        XCTAssertEqual(ComposerCountPills.slackLabel(1), "1 Slack threads")
        XCTAssertEqual(ComposerCountPills.slackRows(slack(1)) { _ in }.count, 1)
    }

    func testZeroSlackHasNoRows() {
        XCTAssertTrue(ComposerCountPills.slackRows([]) { _ in }.isEmpty)
    }

    func testPullRequestCountPillAndRows() {
        let prs = [pr(4, state: .open), pr(9, state: .merged)]
        XCTAssertEqual(ComposerCountPills.pullRequestLabel(prs.count), "2 pull requests")
        XCTAssertEqual(ComposerCountPills.rollupTone(prs), PRBadgeView.tone(.open))
        let opened = expectation(description: "pr")
        let rows = ComposerCountPills.pullRequestRows(prs) { url in
            XCTAssertEqual(url, prs[0].url)
            opened.fulfill()
        }
        XCTAssertEqual(rows.count, 2)
        XCTAssertTrue(rows[1].subtitle.hasPrefix("#9 · github.com/acme/app · Merged"))
        rows[0].open()
        wait(for: [opened], timeout: 1)
    }

    func testZeroPullRequestsHaveNoRows() {
        XCTAssertTrue(ComposerCountPills.pullRequestRows([]) { _ in }.isEmpty)
    }

    func testPillRowRendersOnePillEach() {
        let row = PillRow(frame: CGRect(x: 0, y: 0, width: 320, height: 32))
        var shown: (String, Int)?
        row.onShowList = { title, rows in shown = (title, rows.count) }
        let snapshot = PillSnapshot(
            todos: nil,
            queueCount: 2,
            pullRequest: pr(1),
            slack: slack(3),
            turnRunning: false
        )
        row.set(snapshot, connection: nil, plan: nil, todos: nil, todosOpen: false, queueOpen: false, companions: .init())
        let slack = row.viewWithAccessibilityIdentifier("pill-slack") as? UIControl
        let pulls = row.viewWithAccessibilityIdentifier("pill-pull-requests") as? UIControl
        XCTAssertEqual(slack?.accessibilityLabel, "3 Slack threads")
        XCTAssertEqual(pulls?.accessibilityLabel, "1 pull requests")
        slack?.sendActions(for: .touchUpInside)
        XCTAssertEqual(shown?.0, "Slack threads")
        XCTAssertEqual(shown?.1, 3)
        pulls?.sendActions(for: .touchUpInside)
        XCTAssertEqual(shown?.0, "Pull requests")
        XCTAssertEqual(shown?.1, 1)

        let empty = PillSnapshot(todos: nil, queueCount: 2, pullRequest: nil, slack: [], turnRunning: false)
        row.set(empty, connection: nil, plan: nil, todos: nil, todosOpen: false, queueOpen: false, companions: .init())
        XCTAssertTrue(row.viewWithAccessibilityIdentifier("pill-slack")?.isHidden ?? false)
        XCTAssertTrue(row.viewWithAccessibilityIdentifier("pill-pull-requests")?.isHidden ?? false)
        XCTAssertNotNil(row.findButton(titledContaining: "queued"))
    }

    func testPostedAgeBoundariesAndNewest() {
        let now: Int64 = 1_700_000_000_000
        XCTAssertEqual(PostedAge.label(postedAtMs: 0, nowMs: now), nil)
        XCTAssertEqual(PostedAge.label(postedAtMs: UInt64(now - 10_000), nowMs: now), "now")
        XCTAssertEqual(PostedAge.label(postedAtMs: UInt64(now - 60_000), nowMs: now), "1m")
        XCTAssertEqual(PostedAge.label(postedAtMs: UInt64(now - 4 * 60_000), nowMs: now), "4m")
        XCTAssertEqual(PostedAge.label(postedAtMs: UInt64(now - 2 * 3_600_000), nowMs: now), "2h")
        XCTAssertEqual(PostedAge.label(postedAtMs: UInt64(now - 3 * 86_400_000), nowMs: now), "3d")
        XCTAssertEqual(PostedAge.newest([100, 50, 80]), 100)
        XCTAssertEqual(ComposerCountPills.pillText(count: 3, postedAtMs: UInt64(now - 4 * 60_000), nowMs: now), "3 · 4m")
        let threads = slack(3)
        let rows = ComposerCountPills.slackRows(threads, nowMs: Int64(threads[2].postedAtMs) + 120_000) { _ in }
        XCTAssertTrue(rows[2].subtitle.contains("2m"))
        XCTAssertEqual(PostedAge.newest(threads.map(\.postedAtMs)), threads[2].postedAtMs)
    }

    func testAgeTimerRunsOnlyWhileAnAgedPillIsOnScreen() {
        let row = PillRow(frame: CGRect(x: 0, y: 0, width: 320, height: 32))
        XCTAssertFalse(row.ageRefreshScheduled, "a fresh row schedules nothing")
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 320, height: 100))
        window.addSubview(row)
        let none = PillSnapshot(todos: nil, queueCount: 1, pullRequest: nil, slack: [], turnRunning: false)
        row.set(none, connection: nil, plan: nil, todos: nil, todosOpen: false, queueOpen: false, companions: .init())
        XCTAssertFalse(row.ageRefreshScheduled, "no aged pill: no timer")
        let aged = PillSnapshot(todos: nil, queueCount: 0, pullRequest: nil, slack: slack(1), turnRunning: false)
        row.set(aged, connection: nil, plan: nil, todos: nil, todosOpen: false, queueOpen: false, companions: .init())
        XCTAssertTrue(row.ageRefreshScheduled, "a Slack pill shows an age")
        row.removeFromSuperview()
        XCTAssertFalse(row.ageRefreshScheduled, "off screen: timer stops")
        window.addSubview(row)
        XCTAssertTrue(row.ageRefreshScheduled, "back on screen: timer resumes")
        row.set(none, connection: nil, plan: nil, todos: nil, todosOpen: false, queueOpen: false, companions: .init())
        XCTAssertFalse(row.ageRefreshScheduled, "pill gone: timer stops")
    }

    func testCountPillsSitInTheTrailingGroup() {
        let row = PillRow(frame: CGRect(x: 0, y: 0, width: 320, height: 32))
        let snapshot = PillSnapshot(todos: nil, queueCount: 1, pullRequest: pr(1), slack: slack(2), turnRunning: false)
        row.set(snapshot, connection: nil, plan: nil, todos: nil, todosOpen: false, queueOpen: false, companions: .init())
        let slack = row.viewWithAccessibilityIdentifier("pill-slack")
        XCTAssertNotNil(slack)
        XCTAssertFalse(slack?.isInsideScrollView ?? true)
        XCTAssertFalse(row.viewWithAccessibilityIdentifier("pill-pull-requests")?.isInsideScrollView ?? true)
        XCTAssertTrue(row.findButton(titledContaining: "queued")?.isInsideScrollView ?? false)
    }
}

private extension UIView {
    func viewWithAccessibilityIdentifier(_ id: String) -> UIView? {
        if accessibilityIdentifier == id { return self }
        for child in subviews {
            if let found = child.viewWithAccessibilityIdentifier(id) { return found }
        }
        return nil
    }

    var isInsideScrollView: Bool {
        var view = superview
        while let current = view {
            if current is UIScrollView { return true }
            view = current.superview
        }
        return false
    }

    func findButton(titledContaining needle: String) -> UIButton? {
        if let button = self as? UIButton, button.accessibilityLabel?.contains(needle) == true || (button.configuration?.title?.contains(needle) == true) {
            return button
        }
        for child in subviews {
            if let found = child.findButton(titledContaining: needle) { return found }
        }
        return nil
    }
}
