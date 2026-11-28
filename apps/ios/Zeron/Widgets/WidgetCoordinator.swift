// Drives the Live Activity and the home-screen widget from the app's state,
// and applies quick actions from the controls and Shortcuts. Attached once per
// scene from ZeronHooks; follows `AppModel.observe` (workspace and
// connectivity changes), re-syncs as the app leaves the foreground (the island
// is what the user sees then), clears everything on sign-out, and ends the
// activity on termination.

import UIKit
import WidgetKit

@MainActor
final class WidgetCoordinator {
    static let shared = WidgetCoordinator()

    private let activities = SessionLiveActivityManager()
    private let store = SessionsWidgetStore.shared
    private weak var app: AppModel?
    private weak var window: UIWindow?
    private var observation: AnyObject?
    private var notifications: [NSObjectProtocol] = []
    private var signedIn = false
    private var synced = false
    private var lastSelection: SessionActivitySelection?
    private var widgetGate = WidgetReloadGate()
    /// A timestamp-only change waiting out the gate's window.
    private var deferredWidgetSync: Timer?
    /// ActivityKit calls are async; each runs after the last so a quick
    /// update can't create a second activity next to one still starting.
    private var pending: Task<Void, Never>?

    func attach(app: AppModel, window: UIWindow) {
        self.app = app
        self.window = window
        observation = app.observe { [weak self] in self?.sync() }
        if notifications.isEmpty {
            let center = NotificationCenter.default
            notifications = [
                center.addObserver(forName: UIScene.didEnterBackgroundNotification, object: nil, queue: .main) { _ in
                    MainActor.assumeIsolated { WidgetCoordinator.shared.sync(force: true) }
                },
                center.addObserver(forName: UIApplication.willTerminateNotification, object: nil, queue: .main) { _ in
                    MainActor.assumeIsolated { WidgetCoordinator.shared.teardown() }
                },
                center.addObserver(forName: UIScene.didActivateNotification, object: nil, queue: .main) { _ in
                    MainActor.assumeIsolated { WidgetCoordinator.shared.applyQuickAction() }
                },
                // The intent ran in this process (the app was already up).
                center.addObserver(forName: ZeronQuickAction.posted, object: nil, queue: .main) { _ in
                    MainActor.assumeIsolated { WidgetCoordinator.shared.applyQuickAction() }
                },
            ]
            enqueue { await $0.reconcileExistingActivities() }
        }
        sync(force: true)
        applyQuickAction()
    }

    func sync(force: Bool = false) {
        guard let app else { return }
        if app.isSignedIn != signedIn {
            signedIn = app.isSignedIn
            synced = false
            lastSelection = nil
            if signedIn {
                enqueue { $0.workspaceReady() }
            } else {
                enqueue { await $0.signOut() }
                widgetGate = WidgetReloadGate()
                deferredWidgetSync?.invalidate()
                deferredWidgetSync = nil
                store.clear()
                WidgetCenter.shared.reloadTimelines(ofKind: SessionsWidgetSnapshot.widgetKind)
            }
        }
        guard signedIn else { return }

        // Every workspace revision lands here (a fleet streaming elsewhere
        // moves some chat's `lastActivityMs` every few seconds); the widget
        // only re-renders for what it draws differently.
        let snapshot = SessionsWidgetSnapshot.make(Self.widgetSessions(app))
        switch widgetGate.decide(snapshot, now: Date(), force: force) {
        case .skip:
            break
        case .write:
            deferredWidgetSync?.invalidate()
            deferredWidgetSync = nil
            if store.save(snapshot) {
                WidgetCenter.shared.reloadTimelines(ofKind: SessionsWidgetSnapshot.widgetKind)
            }
        case let .defer(delay):
            if deferredWidgetSync == nil {
                let timer = Timer(timeInterval: delay, repeats: false) { _ in
                    MainActor.assumeIsolated {
                        WidgetCoordinator.shared.deferredWidgetSync = nil
                        WidgetCoordinator.shared.sync()
                    }
                }
                timer.tolerance = delay / 4
                RunLoop.main.add(timer, forMode: .common)
                deferredWidgetSync = timer
            }
        }

        let selection = SessionActivitySelector.select(candidates: Self.candidates(app))
        guard force || !synced || selection != lastSelection else { return }
        synced = true
        lastSelection = selection
        enqueue { await $0.synchronize(selection: selection) }
    }

    private func teardown() {
        enqueue { await $0.appTeardown() }
    }

    private func enqueue(_ work: @escaping @MainActor (SessionLiveActivityManager) async -> Void) {
        let previous = pending
        let manager = activities
        pending = Task { @MainActor in
            await previous?.value
            await work(manager)
        }
    }

    // MARK: Quick actions

    /// Home pops to the session list, live session opens the Live Activity's
    /// headline chat (through the deep-link router, which waits for the row),
    /// new chat opens the new-session page. Signed out, the action is dropped:
    /// the sign-in screen is where the app opens anyway.
    private func applyQuickAction() {
        guard let app, let action = ZeronQuickAction.consume() else { return }
        guard app.isSignedIn, let root = window?.rootViewController as? AppRouter & UIViewController else { return }
        switch action {
        case .home:
            showHome(root)
        case .liveSession:
            if let id = SessionActivitySelector.liveSessionID(in: Self.candidates(app)),
               let url = ZeronDeepLink.url(chatId: id) {
                DeepLinkRouter.shared.open(url)
            } else {
                showHome(root)
            }
        case .newChat:
            DispatchQueue.main.async { root.presentNewSession(prompt: nil) }
        }
    }

    private func showHome(_ root: UIViewController) {
        if root.presentedViewController != nil { root.dismiss(animated: false) }
        (root as? MainTabController)?.popToFrontPage()
    }

    // MARK: State

    /// The front page's sessions: the same set the app's live counts read.
    private static func frontPageSessions(_ app: AppModel) -> [(SessionRowVM, SessionRow)] {
        var seen = Set<String>()
        let page = app.frontPage
        return (page.sessions + page.sectionSessions.values.flatMap { $0 }).compactMap { vm in
            guard seen.insert(vm.id).inserted, let row = app.row(vm.id) else { return nil }
            return (vm, row)
        }
    }

    /// Those that are working, waiting, or finished and unread, plus Agents.
    /// An Agent's coordinator chat is omitted from every session list, so the
    /// front page never contains it; the registry row is the only signal that
    /// the Agent is working or waiting.
    static func candidates(_ app: AppModel) -> [SessionActivityCandidate] {
        frontPageSessions(app).compactMap { candidate($0.1) }
            + app.agentRows.compactMap { agentCandidate($0) }
    }

    /// A working or needs-you Agent is live, titled with the Agent's name.
    /// Idle, paused, sleeping and errored Agents start nothing. An unread
    /// reply is finished work: it does not keep an activity up.
    nonisolated static func agentCandidate(
        chatID: String,
        name: String,
        deviceName: String,
        isOnline: Bool,
        status: AgentStatusKind,
        updatedAt: Int64,
        harnessID: String = ""
    ) -> SessionActivityCandidate? {
        let live: Bool
        let awaiting: Bool
        switch status {
        case .needsYou:
            live = true
            awaiting = true
        case .working:
            live = true
            awaiting = false
        case .unread, .errored, .paused, .idle:
            return nil
        }
        return SessionActivityCandidate(
            chatID: chatID,
            title: name,
            harnessID: harnessID,
            machineName: deviceName,
            awaitingInput: awaiting,
            isOnline: isOnline,
            updatedAt: updatedAt,
            isLive: live
        )
    }

    nonisolated static func agentCandidate(_ agent: AgentRowView) -> SessionActivityCandidate? {
        agentCandidate(
            chatID: agent.chatId,
            name: agent.name,
            deviceName: agent.deviceName ?? "",
            isOnline: agent.deviceOnline,
            status: agent.status,
            updatedAt: agent.lastActivityMs,
            harnessID: agent.harness ?? ""
        )
    }

    nonisolated static func candidate(_ row: SessionRow) -> SessionActivityCandidate? {
        switch row.indicator {
        case .working, .waiting, .awaitingInput, .completed: break
        case .errored, .idle: return nil
        }
        return SessionActivityCandidate(
            chatID: row.id,
            title: row.title,
            harnessID: row.harness ?? "",
            harnessTitle: row.harnessLabel ?? "",
            machineName: row.deviceName ?? "",
            awaitingInput: row.indicator == .awaitingInput,
            isOnline: row.deviceOnline,
            updatedAt: row.lastActivityMs,
            spaceID: row.project?.id ?? "",
            spaceName: row.project?.name ?? "",
            spaceColorIndex: Int(row.project?.colorIndex ?? 0),
            isLive: row.indicator != .completed
        )
    }

    static func widgetSessions(_ app: AppModel) -> [SessionsWidgetSnapshot.Session] {
        frontPageSessions(app).map { widgetSession($0.0, lastActivityMs: $0.1.lastActivityMs) }
    }

    nonisolated static func widgetSession(_ vm: SessionRowVM, lastActivityMs: Int64) -> SessionsWidgetSnapshot.Session {
        let status: SessionsWidgetSnapshot.Status = switch vm.status {
        case .awaiting: .awaiting
        case .working: .working
        // Woke is Activity's mark for a session not looked at since its
        // sleep ended: the widget's nearest word is done.
        case .completed, .woke: .done
        case .errored: .errored
        case .idle: .idle
        }
        return SessionsWidgetSnapshot.Session(
            id: vm.id,
            title: String(vm.title.prefix(120)),
            initial: vm.hasProject ? ProjectTile.letter(vm.projectName) : "H",
            colorIndex: vm.colorIndex,
            status: status,
            updatedAt: Date(timeIntervalSince1970: TimeInterval(lastActivityMs) / 1000)
        )
    }
}

/// When a fresh snapshot is worth writing to the App Group and reloading
/// the widget for. What the widget draws differently — which chats, their
/// status, title, tile and the two counts — goes out at once. Timestamps
/// (the relative time, which the widget ages on its own) and the recency
/// order they give chats of the same status wait for `window` since the
/// last write: a fleet's heartbeats move some chat's `lastActivityMs` every
/// few seconds. Backgrounding writes whatever is pending, since the home
/// screen is what the user sees next.
struct WidgetReloadGate {
    enum Decision: Equatable {
        case skip
        case write
        /// Only timestamps moved; write after this long unless something
        /// visible changes first.
        case `defer`(TimeInterval)
    }

    static let window: TimeInterval = 60

    private(set) var written: SessionsWidgetSnapshot?
    private(set) var writtenAt = Date.distantPast

    /// The snapshot without what the widget ages itself.
    private static func visible(_ snapshot: SessionsWidgetSnapshot) -> SessionsWidgetSnapshot {
        var s = snapshot
        for i in s.sessions.indices { s.sessions[i].updatedAt = .distantPast }
        s.sessions.sort { $0.id < $1.id }
        return s
    }

    mutating func decide(_ snapshot: SessionsWidgetSnapshot, now: Date, force: Bool = false) -> Decision {
        guard snapshot != written else { return .skip }
        let elapsed = now.timeIntervalSince(writtenAt)
        if let written, !force, Self.visible(snapshot) == Self.visible(written), elapsed < Self.window {
            return .defer(Self.window - elapsed)
        }
        written = snapshot
        writtenAt = now
        return .write
    }
}
