// The phone's reading of Zeron's agent sleep: the WatchSleeps wire shape,
// the open chat's record, the banner wording from the core, and the
// directory the home lists and the banner share (one stream per host).

import UIKit
import XCTest
@testable import Zeron

final class AgentSleepTests: XCTestCase {
    /// A `WatchSleeps` frame off the wire (serde camelCase, optional notes
    /// skipped when absent); the banner takes the open chat's record only.
    func testAWatchSleepsFrameDecodesAndFiltersToTheChat() throws {
        let json = """
        {"sleeps":[
          {"id":"sleep-1","chatId":"chat-1","wakeAtMs":1787257800000,"sleptAtMs":1787250600000,
           "reason":"the deploy to finish","wakePrompt":"check the smoke tests"},
          {"id":"sleep-2","chatId":"chat-2","wakeAtMs":1787251000000,"sleptAtMs":1787250600000}
        ]}
        """
        let frame = try JSONDecoder().decode(SleepsFrame.self, from: Data(json.utf8))
        let mine = try XCTUnwrap(AgentSleep.record(for: "chat-1", in: frame))
        XCTAssertEqual(mine.reason, "the deploy to finish")
        XCTAssertEqual(mine.wakeAtMs - mine.sleptAtMs, 7_200_000)
        XCTAssertNil(AgentSleep.record(for: "chat-2", in: frame)?.reason)
        XCTAssertNil(AgentSleep.record(for: "chat-3", in: frame))
    }

    /// Agent rows use the banner's countdown for idle, paused, and unread
    /// (sleeping agents leave an unread status reply). Needs you, a live turn,
    /// and errors still take precedence.
    func testAnAgentRowPrefersNeedsYouOverSleep() {
        let sleep = "Sleeping · wakes in 5 minutes"
        XCTAssertEqual(AgentSleep.rowLine(status: .idle, sleepLabel: sleep), sleep)
        XCTAssertEqual(AgentSleep.rowLine(status: .paused, sleepLabel: "Waking up…"), "Waking up…")
        XCTAssertEqual(AgentSleep.rowLine(status: .unread, sleepLabel: sleep), sleep)
        XCTAssertNil(AgentSleep.rowLine(status: .needsYou, sleepLabel: sleep))
        XCTAssertNil(AgentSleep.rowLine(status: .working, sleepLabel: sleep))
        XCTAssertNil(AgentSleep.rowLine(status: .errored, sleepLabel: sleep))
        XCTAssertNil(AgentSleep.rowLine(status: .idle, sleepLabel: nil))
        XCTAssertNil(AgentSleep.rowLine(status: .idle, sleepLabel: ""))
        XCTAssertNil(AgentSleep.rowLine(status: .unread, sleepLabel: nil))
        XCTAssertNil(AgentSleep.rowLine(status: .unread, sleepLabel: ""))
    }

    // MARK: Home rows

    private func row(_ id: String, _ status: SessionRowVM.Status = .idle, unseen: Bool = false, host: String? = "mac") -> SessionRowVM {
        SessionRowVM(id: id, title: id, projectName: "p", hasProject: true, colorIndex: 0, harness: nil, branch: nil, pr: nil, prNumber: nil, status: status, timeLabel: "1h", unseen: unseen, pinned: false, sendFailed: false, deviceId: host)
    }

    private func sleep(_ id: String, chat: String, wakesIn ms: Int64 = 7_200_000, now: Int64 = 1_787_250_600_000) -> SleepRecord {
        SleepRecord(id: id, chatId: chat, wakeAtMs: now + ms, sleptAtMs: now, reason: nil, wakePrompt: nil)
    }

    /// A chat row's corner is as short as the times beside it; VoiceOver and
    /// the Agent rows get the core's line, without the banner's seconds (rows
    /// refresh twice a minute).
    func testARowCountsDownCoarsely() {
        XCTAssertEqual(AgentSleep.cornerWord(remainingMs: 45_000), "Wakes in 1m")
        XCTAssertEqual(AgentSleep.cornerWord(remainingMs: 300_000), "Wakes in 5m")
        XCTAssertEqual(AgentSleep.cornerWord(remainingMs: 3_600_000), "Wakes in 1h")
        XCTAssertEqual(AgentSleep.cornerWord(remainingMs: 7_200_000), "Wakes in 2h")
        XCTAssertEqual(AgentSleep.cornerWord(remainingMs: 3 * 86_400_000), "Wakes in 3d")
        XCTAssertEqual(AgentSleep.cornerWord(remainingMs: 0), "Waking…")
        // The status-dot look has the moon and the countdown alone.
        XCTAssertEqual(AgentSleep.Row(remainingMs: 45 * 60_000).brief, "45m")
        XCTAssertEqual(AgentSleep.Row(remainingMs: 0).brief, "now")
        XCTAssertEqual(AgentSleep.rowLabel(remainingMs: 7_200_000), "Sleeping · wakes in 2 hours")
        XCTAssertEqual(AgentSleep.rowLabel(remainingMs: 45_000), "Sleeping · wakes in 1 minute")
        XCTAssertEqual(AgentSleep.rowLabel(remainingMs: -5), "Waking up…")
    }

    /// A sleeping chat shows the moon and when it wakes, even when its final
    /// reply is unseen (the bold title still marks unreadness). Live states,
    /// errors, failed sends, and Woke still take precedence over sleep.
    func testASleepingChatRowShowsTheMoonInsteadOfLookingIdle() {
        XCTAssertNil(SessionCell.corner(row("a")))
        var asleep = row("a")
        asleep.agentSleep = AgentSleep.Row(remainingMs: 7_200_000)
        let corner = SessionCell.corner(asleep)
        XCTAssertEqual(corner?.word, "Wakes in 2h")
        XCTAssertEqual(corner?.glyph, .symbol("moon", Palette.secondary))

        var seen = row("a", .completed)
        seen.agentSleep = asleep.agentSleep
        XCTAssertEqual(SessionCell.corner(seen)?.word, "Wakes in 2h")

        var unseen = row("a", .completed, unseen: true)
        XCTAssertEqual(SessionCell.corner(unseen)?.word, "Done")
        unseen.agentSleep = asleep.agentSleep
        let unseenCorner = SessionCell.corner(unseen)
        XCTAssertEqual(unseenCorner?.word, "Wakes in 2h")
        XCTAssertEqual(unseenCorner?.glyph, .symbol("moon", Palette.secondary))

        var working = row("a", .working)
        working.agentSleep = asleep.agentSleep
        XCTAssertEqual(SessionCell.corner(working)?.word, "Working")

        var awaiting = row("a", .awaiting)
        awaiting.agentSleep = asleep.agentSleep
        XCTAssertEqual(SessionCell.corner(awaiting)?.word, "Input")

        var errored = row("a", .errored)
        errored.agentSleep = asleep.agentSleep
        XCTAssertEqual(SessionCell.corner(errored)?.word, "Failed")

        var woke = row("a", .woke)
        woke.agentSleep = asleep.agentSleep
        XCTAssertEqual(SessionCell.corner(woke)?.word, "Woke")

        var sendFailed = row("a", .completed, unseen: true)
        sendFailed.sendFailed = true
        sendFailed.agentSleep = asleep.agentSleep
        XCTAssertEqual(SessionCell.corner(sendFailed)?.word, "Failed")
    }

    // MARK: The directory

    /// What each host lists, by chat; a host listing none again clears its
    /// own chats only, and a repeated frame is not a change.
    func testTheBookKeepsEachHostsListByChat() {
        var book = SleepBook()
        XCTAssertTrue(book.set([sleep("s1", chat: "c1"), sleep("s2", chat: "c2")], host: "mac"))
        XCTAssertTrue(book.set([sleep("s3", chat: "c3")], host: "srv"))
        XCTAssertFalse(book.set([sleep("s3", chat: "c3")], host: "srv"), "the same list again is no change")
        XCTAssertEqual(book.sleep(chatId: "c2")?.host, "mac")
        XCTAssertEqual(book.sleep(chatId: "c3")?.record.id, "s3")
        // A new frame is the host's whole list: c1 woke.
        XCTAssertTrue(book.set([sleep("s2", chat: "c2")], host: "mac"))
        XCTAssertNil(book.sleep(chatId: "c1"))
        XCTAssertTrue(book.set([], host: "mac"))
        XCTAssertNil(book.sleep(chatId: "c2"))
        XCTAssertNotNil(book.sleep(chatId: "c3"))
        XCTAssertFalse(book.set([], host: "mac"))
        XCTAssertTrue(book.set([], host: "srv"))
        XCTAssertTrue(book.isEmpty)
    }

    /// However many lists and open chats want a host, it is followed once;
    /// it is let go, and its sleeps forgotten, when the last of them goes.
    @MainActor
    func testAHostIsFollowedOnceHoweverManyWantIt() {
        let directory = SleepDirectory(relay: { _ in nil }, active: { true })
        var list: SleepDirectory.Claim? = directory.claim()
        let chat = directory.claim()
        directory.follow(["mac", "srv", ""], for: list!)
        directory.follow(["mac"], for: chat)
        XCTAssertEqual(directory.followedHosts, ["mac", "srv"])

        directory.ingest([sleep("s1", chat: "c1")], host: "mac")
        directory.ingest([sleep("s2", chat: "c2")], host: "srv")
        // A host nobody claimed is nobody's to list.
        directory.ingest([sleep("s9", chat: "c9")], host: "stray")
        XCTAssertNil(directory.record(chatId: "c9"))

        list = nil
        XCTAssertEqual(directory.followedHosts, ["mac"])
        XCTAssertNotNil(directory.record(chatId: "c1"), "the open chat still follows its host")
        XCTAssertNil(directory.record(chatId: "c2"), "nothing watches srv for the wake any more")

        directory.signOut()
        XCTAssertTrue(directory.followedHosts.isEmpty)
        XCTAssertTrue(directory.isEmpty)
    }

    /// Signed out, or in the demo: no host is followed.
    @MainActor
    func testNothingIsFollowedWhileInactive() {
        var active = false
        let directory = SleepDirectory(relay: { _ in nil }, active: { active })
        let claim = directory.claim()
        directory.follow(["mac"], for: claim)
        XCTAssertTrue(directory.followedHosts.isEmpty)
        active = true
        directory.follow(["mac"], for: claim)
        XCTAssertEqual(directory.followedHosts, ["mac"])
    }

    /// Rows update live: observers hear a sleep arrive and leave (the wake,
    /// Wake now, or the host's stream ending), not a frame that says nothing
    /// new, and the row is decorated only while its host lists the sleep.
    @MainActor
    func testRowsShowASleepUntilItsHostStopsListingIt() {
        let now: Int64 = 1_787_250_600_000
        let directory = SleepDirectory(relay: { _ in nil }, active: { true })
        let claim = directory.claim()
        directory.follow(["mac"], for: claim)
        var heard = 0
        let token = directory.observe { heard += 1 }

        XCTAssertNil(directory.decorate(row("c1"), nowMs: now).agentSleep)
        directory.ingest([sleep("s1", chat: "c1", now: now)], host: "mac")
        XCTAssertEqual(heard, 1)
        let asleep = directory.decorate(row("c1"), nowMs: now)
        XCTAssertEqual(asleep.agentSleep?.corner, "Wakes in 2h")
        XCTAssertEqual(asleep.agentSleep?.label, "Sleeping · wakes in 2 hours")
        XCTAssertEqual(directory.decorate(row("c1"), nowMs: now + 7_200_000).agentSleep?.corner, "Waking…")
        XCTAssertNil(directory.decorate(row("c2"), nowMs: now).agentSleep)
        XCTAssertEqual(directory.rowLabel(chatId: "c1", nowMs: now), "Sleeping · wakes in 2 hours")
        XCTAssertNotNil(directory.wakeNowAction(chatId: "c1"))
        XCTAssertNil(directory.wakeNowAction(chatId: "c2"))

        directory.ingest([sleep("s1", chat: "c1", now: now)], host: "mac")
        XCTAssertEqual(heard, 1, "the same list again redraws nothing")

        // Woke, Wake now, or the stream ended (`onGone` lists nothing).
        directory.ingest([], host: "mac")
        XCTAssertEqual(heard, 2)
        XCTAssertNil(directory.decorate(row("c1"), nowMs: now).agentSleep)
        XCTAssertNil(directory.rowLabel(chatId: "c1", nowMs: now))
        _ = token
    }

    /// The core's wording, so the phone and the desktop count down alike.
    func testTheBannerCountsDownThenAnnouncesTheWake() {
        XCTAssertEqual(sleepTrailerLabel(remainingMs: 300_000), "Sleeping · wakes in 5 minutes")
        XCTAssertEqual(sleepTrailerLabel(remainingMs: 45_000), "Sleeping · wakes in 45 seconds")
        XCTAssertEqual(sleepTrailerLabel(remainingMs: 0), "Waking up…")
    }

    @MainActor
    func testTheBannerShowsTheReasonAndWakeNow() {
        let banner = SleepBanner()
        banner.record = SleepRecord(id: "s", chatId: "c", wakeAtMs: AgentSleep.nowMs() + 600_000,
                                    sleptAtMs: 0, reason: "CI to go green", wakePrompt: nil)
        let labels = banner.allSubviews.compactMap { $0 as? UILabel }.compactMap(\.text)
        XCTAssertTrue(labels.contains { $0.hasPrefix("Sleeping · wakes in") }, "\(labels)")
        XCTAssertTrue(labels.contains("CI to go green"))
        let wake = banner.allSubviews.compactMap { $0 as? UIButton }.first
        XCTAssertEqual(wake?.configuration?.title, "Wake now")
    }

    /// The session bottom stack sizes itself with a .defaultHigh fill-width
    /// constraint. The sleep banner must not out-hug that, or the composer,
    /// pills and banner all collapse to the banner's text width.
    @MainActor
    func testSleepBannerKeepsTheComposerFullWidth() {
        let width: CGFloat = 360
        let host = UIView(frame: CGRect(x: 0, y: 0, width: width, height: 200))
        let window = UIWindow(frame: host.frame)
        window.addSubview(host)
        window.makeKeyAndVisible()

        let stack = UIStackView()
        stack.axis = .vertical
        stack.alignment = .fill
        stack.translatesAutoresizingMaskIntoConstraints = false
        let composer = UIView()
        composer.translatesAutoresizingMaskIntoConstraints = false
        composer.heightAnchor.constraint(equalToConstant: 44).isActive = true
        stack.addArrangedSubview(composer)
        host.addSubview(stack)
        let fill = stack.widthAnchor.constraint(equalTo: host.widthAnchor, constant: -24)
        fill.priority = .defaultHigh
        NSLayoutConstraint.activate([
            stack.centerXAnchor.constraint(equalTo: host.centerXAnchor),
            stack.leadingAnchor.constraint(greaterThanOrEqualTo: host.leadingAnchor, constant: 12),
            stack.bottomAnchor.constraint(equalTo: host.bottomAnchor),
            fill,
        ])
        host.layoutIfNeeded()
        let full = composer.bounds.width
        XCTAssertEqual(full, width - 24, accuracy: 1)

        let banner = SleepBanner()
        banner.record = SleepRecord(id: "s", chatId: "c", wakeAtMs: AgentSleep.nowMs() + 600_000,
                                    sleptAtMs: 0, reason: nil, wakePrompt: nil)
        banner.isHidden = false
        stack.insertArrangedSubview(banner, at: 0)
        host.layoutIfNeeded()
        XCTAssertEqual(composer.bounds.width, full, accuracy: 1)
        XCTAssertEqual(banner.bounds.width, full, accuracy: 1)
    }
}

private extension UIView {
    var allSubviews: [UIView] { subviews + subviews.flatMap(\.allSubviews) }
}
