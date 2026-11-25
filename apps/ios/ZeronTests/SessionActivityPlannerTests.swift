import XCTest
@testable import Zeron

final class SessionActivityPlannerTests: XCTestCase {
    private let selection = SessionActivitySelection(
        sessionID: "chat-1",
        status: .working,
        sessionName: "Fix login",
        harnessID: "claude-code",
        machineName: "Studio Mac",
        liveCount: 1,
        isOnline: true
    )

    func testDoesNotStartUnlessSomethingIsHappening() {
        let notReady = SessionActivityPlanner.makePlan(
            enabled: true, supported: true, ready: false,
            selection: selection, existing: []
        )
        let noSession = SessionActivityPlanner.makePlan(
            enabled: true, supported: true, ready: true,
            selection: nil, existing: []
        )
        let offline = SessionActivityPlanner.makePlan(
            enabled: true, supported: true, ready: true,
            selection: SessionActivitySelection(
                sessionID: selection.sessionID,
                status: .working,
                isOnline: false
            ),
            existing: []
        )
        let active = SessionActivityPlanner.makePlan(
            enabled: true, supported: true, ready: true,
            selection: selection, existing: []
        )

        XCTAssertFalse(notReady.shouldCreate)
        XCTAssertFalse(noSession.shouldCreate)
        XCTAssertFalse(offline.shouldCreate)
        XCTAssertTrue(active.shouldCreate)
    }

    func testDeduplicatesAndKeepsMatchingSession() {
        let plan = SessionActivityPlanner.makePlan(
            enabled: true, supported: true, ready: true,
            selection: selection,
            existing: [
                ExistingSessionActivity(activityID: "matching", sessionID: selection.sessionID),
                ExistingSessionActivity(activityID: "duplicate", sessionID: selection.sessionID),
                ExistingSessionActivity(activityID: "old", sessionID: "chat-2"),
            ]
        )
        XCTAssertEqual(plan.keptActivityID, "matching")
        XCTAssertEqual(Set(plan.activityIDsToEnd), ["duplicate", "old"])
        XCTAssertTrue(plan.shouldUpdateKeptActivity)
        XCTAssertFalse(plan.shouldCreate)
    }

    func testDisabledUnsupportedOrSignedOutEndsExisting() {
        let existing = [ExistingSessionActivity(activityID: "existing", sessionID: selection.sessionID)]
        for plan in [
            SessionActivityPlanner.makePlan(
                enabled: false, supported: true, ready: true,
                selection: selection, existing: existing
            ),
            SessionActivityPlanner.makePlan(
                enabled: true, supported: false, ready: true,
                selection: selection, existing: existing
            ),
            SessionActivityPlanner.makePlan(
                enabled: true, supported: true, ready: false,
                selection: selection, existing: existing
            ),
            SessionActivityPlanner.makePlan(
                enabled: true, supported: true, ready: true,
                selection: nil, existing: existing
            ),
        ] {
            XCTAssertNil(plan.keptActivityID)
            XCTAssertEqual(plan.activityIDsToEnd, ["existing"])
            XCTAssertFalse(plan.shouldCreate)
            XCTAssertFalse(plan.shouldUpdateKeptActivity)
        }
    }

    /// Agents live outside the session list. A working coordinator is still a
    /// Live Activity, titled with the Agent, and it ends once the Agent is idle.
    func testWorkingAgentCoordinatorStartsAnActivity() {
        let agent = WidgetCoordinator.agentCandidate(
            chatID: "coord-1",
            name: "Forge",
            deviceName: "Studio Mac",
            isOnline: true,
            status: .working,
            updatedAt: 40
        )
        let picked = SessionActivitySelector.select(candidates: [agent].compactMap { $0 })
        XCTAssertEqual(picked?.sessionID, "coord-1")
        XCTAssertEqual(picked?.sessionName, "Forge")
        XCTAssertEqual(picked?.status, .working)
        XCTAssertEqual(picked?.sessionCount, 1)
        XCTAssertEqual(
            SessionActivityPresentation.tapChatId(
                for: SessionActivityAttributes.ContentState(status: .working, sessionCount: 1),
                sessionID: picked?.sessionID ?? ""
            ),
            "coord-1"
        )

        let needsYou = WidgetCoordinator.agentCandidate(
            chatID: "coord-2", name: "Scout", deviceName: "Mac",
            isOnline: true, status: .needsYou, updatedAt: 1
        )
        let both = SessionActivitySelector.select(
            candidates: [agent, needsYou].compactMap { $0 }
        )
        XCTAssertEqual(both?.sessionID, "coord-2", "needs-you outranks a working Agent")

        XCTAssertNil(
            WidgetCoordinator.agentCandidate(
                chatID: "coord-1", name: "Forge", deviceName: "Mac",
                isOnline: true, status: .idle, updatedAt: 99
            )
        )
        XCTAssertNil(SessionActivitySelector.select(candidates: []))
    }

    func testSelectorPrefersAwaitingThenRecentWorking() {
        let older = SessionActivityCandidate(
            chatID: "a", title: "Old work", harnessID: "claude-code",
            machineName: "Mac", awaitingInput: false, isOnline: true, updatedAt: 10
        )
        let newer = SessionActivityCandidate(
            chatID: "b", title: "New work", harnessID: "codex",
            machineName: "VPS", awaitingInput: false, isOnline: true, updatedAt: 20
        )
        let awaiting = SessionActivityCandidate(
            chatID: "c", title: "Needs you", harnessID: "cursor",
            machineName: "Mac", awaitingInput: true, isOnline: true, updatedAt: 5
        )
        let picked = SessionActivitySelector.select(candidates: [older, newer, awaiting])
        XCTAssertEqual(picked?.sessionID, "c")
        XCTAssertEqual(picked?.status, .awaitingInput)
        XCTAssertEqual(picked?.liveCount, 3)

        let working = SessionActivitySelector.select(candidates: [older, newer])
        XCTAssertEqual(working?.sessionID, "b")
        XCTAssertEqual(working?.status, .working)
        XCTAssertEqual(SessionActivitySelector.liveSessionID(in: [older, newer]), "b")
    }

    func testSelectorMarksHostOfflineWithoutStartingFromPresenceAlone() {
        let offline = SessionActivityCandidate(
            chatID: "a", title: "Work", harnessID: "claude-code",
            machineName: "Mac", awaitingInput: false, isOnline: false, updatedAt: 10
        )
        let picked = SessionActivitySelector.select(candidates: [offline])
        XCTAssertEqual(picked?.status, .hostOffline)
        XCTAssertFalse(picked?.isOnline ?? true)
        XCTAssertNil(SessionActivitySelector.select(candidates: []))
    }

    /// The row's harness label wins; the static table covers rows without one.
    func testHarnessTitlePrefersTheRowLabel() {
        let labelled = SessionActivityCandidate(
            chatID: "a", title: "Work", harnessID: "claude-code", harnessTitle: "Claude Code",
            machineName: "Mac", awaitingInput: false, isOnline: true, updatedAt: 10
        )
        let bare = SessionActivityCandidate(
            chatID: "a", title: "Work", harnessID: "cursor",
            machineName: "Mac", awaitingInput: false, isOnline: true, updatedAt: 10
        )
        XCTAssertEqual(SessionActivitySelector.select(candidates: [labelled])?.harnessTitle, "Claude Code")
        XCTAssertEqual(SessionActivitySelector.select(candidates: [bare])?.harnessTitle, "Cursor")
        XCTAssertEqual(SessionActivityPresentation.harnessSymbol("cursor"), "cursorarrow")
    }

    /// The cluster is one disc per project, not per session: two chats in the
    /// same project are one circle, and it takes on the more urgent of their
    /// two states.
    func testActiveSpacesCollapseSessionsPerProject() {
        let working = SessionActivityCandidate(
            chatID: "a", title: "Work", harnessID: "codex", machineName: "Mac",
            awaitingInput: false, isOnline: true, updatedAt: 30,
            spaceID: "space-1", spaceName: "zeron", spaceColorIndex: 3
        )
        let awaitingSameSpace = SessionActivityCandidate(
            chatID: "b", title: "Reply", harnessID: "codex", machineName: "Mac",
            awaitingInput: true, isOnline: true, updatedAt: 20,
            spaceID: "space-1", spaceName: "zeron", spaceColorIndex: 3
        )
        let otherSpace = SessionActivityCandidate(
            chatID: "c", title: "Other", harnessID: "cursor", machineName: "VPS",
            awaitingInput: false, isOnline: true, updatedAt: 25,
            spaceID: "space-2", spaceName: "edge", spaceColorIndex: 5
        )
        let picked = SessionActivitySelector.select(
            candidates: [working, awaitingSameSpace, otherSpace]
        )
        XCTAssertEqual(picked?.liveCount, 3, "every session still counts as live")
        XCTAssertEqual(picked?.activeSpaceCount, 2, "but only two projects")
        XCTAssertEqual(picked?.activeSpaces.map(\.id), ["space-1", "space-2"])
        XCTAssertEqual(picked?.activeSpaces.map(\.colorIndex), [3, 5])
        XCTAssertEqual(picked?.activeSpaces.first?.initial, "Z")
        XCTAssertEqual(
            picked?.activeSpaces.first?.awaitingInput, true,
            "one awaiting session makes the whole project awaiting"
        )
        XCTAssertEqual(picked?.activeSpaces.last?.awaitingInput, false)
    }

    /// Sessions started outside any project are live but have no project to
    /// draw.
    func testSessionsWithoutAProjectContributeNoCircle() {
        let loose = SessionActivityCandidate(
            chatID: "a", title: "Scratch", harnessID: "codex", machineName: "Mac",
            awaitingInput: false, isOnline: true, updatedAt: 10
        )
        let picked = SessionActivitySelector.select(candidates: [loose])
        XCTAssertEqual(picked?.liveCount, 1)
        XCTAssertEqual(picked?.activeSpaceCount, 0)
        XCTAssertTrue(picked?.activeSpaces.isEmpty ?? false)
    }

    /// The banner can only draw a few discs, so the selection is capped while
    /// the total keeps counting — that is what the "N projects" copy and the
    /// overflow arithmetic read.
    func testActiveSpacesAreCappedButStillCounted() {
        let candidates = (0..<9).map { index in
            SessionActivityCandidate(
                chatID: "chat-\(index)", title: "Work", harnessID: "codex",
                machineName: "Mac", awaitingInput: false, isOnline: true,
                updatedAt: Int64(100 - index),
                spaceID: "space-\(index)", spaceName: "project-\(index)"
            )
        }
        let picked = SessionActivitySelector.select(candidates: candidates)
        XCTAssertEqual(picked?.activeSpaceCount, 9)
        XCTAssertEqual(
            picked?.activeSpaces.count, SessionActivityPresentation.maxLockScreenSpaces
        )
        XCTAssertEqual(
            picked?.activeSpaces.prefix(3).map(\.id), ["space-0", "space-1", "space-2"],
            "most urgent first, matching the session ranking"
        )
        XCTAssertEqual(
            SessionActivityPresentation.hiddenSpaceCount(
                shown: picked?.activeSpaces.count ?? 0, total: picked?.activeSpaceCount ?? 0
            ),
            3
        )
    }

    /// A finished session ("Done" in the list) still draws its project, but it
    /// is not live, so it neither counts toward "N live" nor takes the headline
    /// from a running session.
    func testFinishedSessionsDrawACircleWithoutCountingAsLive() {
        let working = SessionActivityCandidate(
            chatID: "a", title: "Work", harnessID: "codex", machineName: "Mac",
            awaitingInput: false, isOnline: true, updatedAt: 10,
            spaceID: "space-working", spaceName: "alpha"
        )
        let done = SessionActivityCandidate(
            chatID: "b", title: "Shipped", harnessID: "codex", machineName: "Mac",
            awaitingInput: false, isOnline: true, updatedAt: 999,
            spaceID: "space-done", spaceName: "beta", isLive: false
        )
        let picked = SessionActivitySelector.select(candidates: [done, working])
        XCTAssertEqual(picked?.sessionID, "a", "the running session headlines, not the newer Done one")
        XCTAssertEqual(picked?.liveCount, 1, "Done is not live")
        XCTAssertEqual(picked?.activeSpaceCount, 2, "but it still has a circle")
        XCTAssertEqual(picked?.activeSpaces.map(\.id), ["space-working", "space-done"])
        XCTAssertEqual(picked?.activeSpaces.first?.finished, false)
        XCTAssertEqual(picked?.activeSpaces.last?.finished, true)
    }

    /// With everything finished there is nothing to report, so the activity ends
    /// rather than sitting on the lock screen with a full cluster.
    func testFinishedSessionsAloneStartNoActivity() {
        let done = SessionActivityCandidate(
            chatID: "a", title: "Shipped", harnessID: "codex", machineName: "Mac",
            awaitingInput: false, isOnline: true, updatedAt: 10,
            spaceID: "space-1", spaceName: "alpha", isLive: false
        )
        XCTAssertNil(SessionActivitySelector.select(candidates: [done]))
    }

    /// A project someone is still working in is not finished just because
    /// another of its chats is.
    func testProjectWithAnyLiveSessionIsNotFinished() {
        let done = SessionActivityCandidate(
            chatID: "a", title: "Shipped", harnessID: "codex", machineName: "Mac",
            awaitingInput: false, isOnline: true, updatedAt: 999,
            spaceID: "space-1", spaceName: "alpha", isLive: false
        )
        let working = SessionActivityCandidate(
            chatID: "b", title: "Still going", harnessID: "codex", machineName: "Mac",
            awaitingInput: false, isOnline: true, updatedAt: 5,
            spaceID: "space-1", spaceName: "alpha"
        )
        let picked = SessionActivitySelector.select(candidates: [done, working])
        XCTAssertEqual(picked?.activeSpaces.count, 1)
        XCTAssertEqual(picked?.activeSpaces.first?.finished, false)
    }

    /// An awaiting project leads the cluster even when a working session in
    /// another project is more recent.
    func testAwaitingProjectLeadsTheCluster() {
        let recentWorking = SessionActivityCandidate(
            chatID: "a", title: "Work", harnessID: "codex", machineName: "Mac",
            awaitingInput: false, isOnline: true, updatedAt: 999,
            spaceID: "space-working", spaceName: "alpha"
        )
        let staleAwaiting = SessionActivityCandidate(
            chatID: "b", title: "Reply", harnessID: "codex", machineName: "Mac",
            awaitingInput: true, isOnline: true, updatedAt: 1,
            spaceID: "space-awaiting", spaceName: "beta"
        )
        let picked = SessionActivitySelector.select(candidates: [recentWorking, staleAwaiting])
        XCTAssertEqual(picked?.activeSpaces.first?.id, "space-awaiting")
    }
}

final class SessionActivityPresentationTests: XCTestCase {
    func testContentStateContainsOnlyPublicFields() throws {
        let state = SessionActivityAttributes.ContentState(
            status: .working,
            sessionName: "Fix login flow",
            harnessID: "claude-code",
            harnessTitle: "Claude",
            machineName: "Studio Mac",
            liveCount: 2
        )
        let json = try JSONSerialization.jsonObject(
            with: JSONEncoder().encode(state)
        ) as? [String: Any]
        XCTAssertEqual(
            Set(json?.keys.map { $0 } ?? []),
            [
                "status", "sessionName", "harnessID", "harnessTitle",
                "machineName", "liveCount", "activeSpaces", "activeSpaceCount",
                "sessionCount",
            ]
        )
        for forbidden in ["token", "address", "origin", "cpu", "metrics", "timestamp", "elapsed"] {
            XCTAssertNil(json?[forbidden])
        }
        XCTAssertEqual(
            SessionActivityPresentation.visibleText(for: state),
            ["Zeron", "Fix login flow", "Studio Mac", "Working", "2 live"]
        )
    }

    /// The manager's content state is the selection, trimmed and capped, with
    /// an offline host overriding the status.
    func testManagerContentStateFromSelection() {
        var offline = SessionActivitySelection(
            sessionID: "chat-1",
            status: .awaitingInput,
            sessionName: "  Fix login  ",
            harnessID: "codex",
            machineName: String(repeating: "m", count: 100),
            liveCount: -1,
            isOnline: false
        )
        offline.activeSpaces = (0..<9).map { SessionActivitySpace(id: "s\($0)", initial: "S", awaitingInput: false) }
        let state = SessionLiveActivityManager.contentState(for: offline)
        XCTAssertEqual(state.status, .hostOffline)
        XCTAssertEqual(state.sessionName, "Fix login")
        XCTAssertEqual(state.harnessTitle, "Codex")
        XCTAssertEqual(state.machineName.count, 64)
        XCTAssertEqual(state.liveCount, 0)
        XCTAssertEqual(state.activeSpaces.count, SessionActivityPresentation.maxLockScreenSpaces)
    }

    /// A project contributes an id, one letter and a palette slot. Folder names
    /// and paths are user data and have no business on a lock screen.
    func testActiveSpacesCarryNoFolderNames() throws {
        let state = SessionActivityAttributes.ContentState(
            status: .working,
            sessionName: "Fix login flow",
            liveCount: 2,
            activeSpaces: [
                SessionActivitySpace(
                    id: "space-1",
                    initial: SessionActivitySpace.initial(of: "Secret Client Work"),
                    colorIndex: 2,
                    awaitingInput: true
                )
            ],
            activeSpaceCount: 1
        )
        let encoded = String(data: try JSONEncoder().encode(state), encoding: .utf8) ?? ""
        XCTAssertTrue(encoded.contains("space-1"))
        XCTAssertTrue(encoded.contains("\"S\""))
        XCTAssertFalse(encoded.contains("Secret"))
        XCTAssertFalse(encoded.contains("Client"))

        XCTAssertTrue(
            SessionActivityPresentation.visibleText(for: state).contains("1 project")
        )
        XCTAssertTrue(
            SessionActivityPresentation.collapsedVisibleText(for: state).contains("1 project")
        )
    }

    /// The banner draws projects, not sessions, so no second session title
    /// reaches the payload — only the count of them, which decides the tap.
    func testSessionTitlesNeverReachTheContentState() throws {
        let picked = try XCTUnwrap(
            SessionActivitySelector.select(
                candidates: [
                    SessionActivityCandidate(
                        chatID: "chat-1", title: "Fix pairing", harnessID: "codex",
                        machineName: "Studio Mac", awaitingInput: false, isOnline: true,
                        updatedAt: 20, spaceID: "space-1", spaceName: "Secret Client Work"
                    ),
                    SessionActivityCandidate(
                        chatID: "chat-2", title: "Rotate the signing key", harnessID: "codex",
                        machineName: "Studio Mac", awaitingInput: false, isOnline: true,
                        updatedAt: 10, spaceID: "space-1", spaceName: "Secret Client Work"
                    ),
                ]
            )
        )
        XCTAssertEqual(picked.sessionCount, 2)
        XCTAssertEqual(picked.activeSpaces.map(\.id), ["space-1"])

        let encoded = String(
            data: try JSONEncoder().encode(SessionLiveActivityManager.contentState(for: picked)),
            encoding: .utf8
        ) ?? ""
        XCTAssertFalse(encoded.contains("Rotate"))
        XCTAssertFalse(encoded.contains("Secret"))
        XCTAssertFalse(encoded.contains("Client"))
    }

    /// Every session with recent activity counts, live or finished — the tap
    /// is ambiguous either way.
    func testSessionCountIncludesFinishedSessions() {
        let candidates = (0..<5).map { index in
            SessionActivityCandidate(
                chatID: "chat-\(index)", title: "Work \(index)", harnessID: "codex",
                machineName: "Mac", awaitingInput: false, isOnline: true,
                updatedAt: Int64(100 - index),
                spaceID: "space-\(index)", spaceName: "project-\(index)"
            )
        }
        let done = SessionActivityCandidate(
            chatID: "chat-done", title: "Shipped", harnessID: "codex",
            machineName: "Mac", awaitingInput: false, isOnline: true, updatedAt: 999,
            spaceID: "space-done", spaceName: "beta", isLive: false
        )
        let picked = SessionActivitySelector.select(candidates: candidates + [done])
        XCTAssertEqual(picked?.sessionCount, 6)
        XCTAssertEqual(picked?.liveCount, 5, "the finished one is counted but not live")
    }

    func testLockScreenAccessibilityNamesTheCluster() {
        let state = SessionActivityAttributes.ContentState(
            status: .awaitingInput,
            sessionName: "Fix pairing",
            liveCount: 2,
            activeSpaces: [
                SessionActivitySpace(id: "a", initial: "C", awaitingInput: true),
                SessionActivitySpace(id: "b", initial: "E", awaitingInput: false),
            ],
            activeSpaceCount: 4,
            sessionCount: 5
        )
        XCTAssertEqual(
            SessionActivityPresentation.lockScreenAccessibilityLabel(for: state),
            "Zeron, 2 live, 4 projects, Needs a reply"
        )
    }

    /// With no project to draw, the banner falls back to naming the session,
    /// so the label does too.
    func testLockScreenAccessibilityFallsBackWithoutProjects() {
        XCTAssertEqual(
            SessionActivityPresentation.lockScreenAccessibilityLabel(
                for: SessionActivityAttributes.ContentState(
                    status: .working, sessionName: "Scratch", machineName: "Mac", liveCount: 1
                )
            ),
            "Zeron, Scratch, Mac, Working, 1 live"
        )
    }

    /// A banner covering more than one session has no obvious target, so the
    /// tap just opens the app rather than guessing at the headline; a single
    /// session opens its chat through the zeron://open/chat link.
    func testTapOpensTheChatOnlyForASingleSession() {
        func state(sessions: Int) -> SessionActivityAttributes.ContentState {
            SessionActivityAttributes.ContentState(
                status: .working,
                sessionName: "Fix pairing",
                sessionCount: sessions
            )
        }

        XCTAssertEqual(
            SessionActivityPresentation.tapChatId(for: state(sessions: 1), sessionID: "chat-1"),
            "chat-1"
        )
        XCTAssertNil(
            SessionActivityPresentation.tapChatId(for: state(sessions: 2), sessionID: "chat-1"),
            "a finished-but-unread session still makes the tap ambiguous"
        )
        XCTAssertNil(SessionActivityPresentation.tapChatId(for: state(sessions: 4), sessionID: "chat-1"))
        XCTAssertNil(SessionActivityPresentation.tapChatId(for: state(sessions: 1), sessionID: ""))

        let url = SessionActivityPresentation.tapChatId(for: state(sessions: 1), sessionID: "chat 1")
            .flatMap { ZeronDeepLink.url(chatId: $0) }
        XCTAssertEqual(url?.absoluteString, "zeron://open/chat/chat%201")
        XCTAssertEqual(url.flatMap(ZeronDeepLink.parse)?.chatId, "chat 1")
    }

    func testSpaceInitialSkipsPunctuationAndFallsBack() {
        XCTAssertEqual(SessionActivitySpace.initial(of: "zeron"), "Z")
        XCTAssertEqual(SessionActivitySpace.initial(of: "  .dotfiles"), "D")
        XCTAssertEqual(SessionActivitySpace.initial(of: "3d-engine"), "3")
        XCTAssertEqual(SessionActivitySpace.initial(of: "~/"), "•")
        XCTAssertEqual(SessionActivitySpace.initial(of: ""), "•")
    }

    func testProjectCopyAndOverflow() {
        XCTAssertNil(SessionActivityPresentation.activeSpacesLabel(0))
        XCTAssertEqual(SessionActivityPresentation.activeSpacesLabel(1), "1 project")
        XCTAssertEqual(SessionActivityPresentation.activeSpacesLabel(4), "4 projects")
        XCTAssertEqual(SessionActivityPresentation.hiddenSpaceCount(shown: 3, total: 5), 2)
        XCTAssertEqual(SessionActivityPresentation.hiddenSpaceCount(shown: 3, total: 2), 0)
    }

    func testCollapsedPillOmitsMachineAndSessionTitle() {
        let state = SessionActivityAttributes.ContentState(
            status: .working,
            sessionName: "Fix login flow",
            harnessID: "claude-code",
            harnessTitle: "Claude",
            machineName: "Studio Mac",
            liveCount: 3
        )
        let visible = SessionActivityPresentation.collapsedVisibleText(for: state)
        XCTAssertEqual(visible, ["Zeron", "Working", "3"])
        XCTAssertFalse(visible.joined().contains("Studio Mac"))
        XCTAssertFalse(visible.joined().contains("Fix login"))
    }

    func testDisplayNameFallsBackToHarnessThenSession() {
        let unnamed = SessionActivityAttributes.ContentState(
            status: .working,
            sessionName: "  ",
            harnessTitle: "Claude"
        )
        XCTAssertEqual(unnamed.displaySessionName, "Claude")
        XCTAssertEqual(
            SessionActivityAttributes.ContentState(status: .working).displaySessionName,
            "Session"
        )
    }

    func testLiveCountCopy() {
        XCTAssertNil(SessionActivityPresentation.liveCountLabel(0))
        XCTAssertEqual(SessionActivityPresentation.liveCountLabel(1), "1 live")
        XCTAssertEqual(SessionActivityPresentation.liveCountLabel(4), "4 live")
        XCTAssertEqual(SessionActivityPresentation.compactLiveCount(9), "9")
        XCTAssertEqual(SessionActivityPresentation.compactLiveCount(10), "9+")
    }

    /// The extension's palette copy must stay in step with the app's.
    func testProjectTonesMatchTheAppPalette() {
        XCTAssertEqual(ZeronProjectTone.tones.count, Palette.projectDots.count)
        let dark = UITraitCollection(userInterfaceStyle: .dark)
        let light = UITraitCollection(userInterfaceStyle: .light)
        for (index, dot) in Palette.projectDots.enumerated() {
            let tone = UIColor(ZeronProjectTone.color(index))
            XCTAssertEqual(tone.resolvedColor(with: dark).hexRGB, dot.resolvedColor(with: dark).hexRGB, "slot \(index) dark")
            XCTAssertEqual(tone.resolvedColor(with: light).hexRGB, dot.resolvedColor(with: light).hexRGB, "slot \(index) light")
        }
    }
}

private extension UIColor {
    var hexRGB: UInt32 {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        getRed(&r, green: &g, blue: &b, alpha: &a)
        return UInt32((r * 255).rounded()) << 16 | UInt32((g * 255).rounded()) << 8 | UInt32((b * 255).rounded())
    }
}
