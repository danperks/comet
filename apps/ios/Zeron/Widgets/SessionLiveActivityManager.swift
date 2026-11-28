// Local ActivityKit manager: one activity, pushType nil, stale after 30
// minutes, teardown ends immediately. No APNs — updates only while iOS keeps
// the app running.

@preconcurrency import ActivityKit
import Foundation

@MainActor
final class SessionLiveActivityManager {
    static let activeStaleInterval: TimeInterval = 30 * 60

    private var isReady = false

    func workspaceReady() {
        isReady = true
    }

    func reconcileExistingActivities() async {
        let activities = Activity<SessionActivityAttributes>.activities
        guard activities.count > 1 else { return }
        for activity in activities.dropFirst() {
            await end(activity, dismissalPolicy: .immediate)
        }
    }

    func synchronize(selection: SessionActivitySelection?, now: Date = Date()) async {
        let activities = Activity<SessionActivityAttributes>.activities
        let supported = ActivityAuthorizationInfo().areActivitiesEnabled
        let plan = SessionActivityPlanner.makePlan(
            enabled: true,
            supported: supported,
            ready: isReady,
            selection: selection,
            existing: activities.map {
                ExistingSessionActivity(activityID: $0.id, sessionID: $0.attributes.sessionID)
            }
        )

        for activity in activities where plan.activityIDsToEnd.contains(activity.id) {
            await end(activity, dismissalPolicy: .immediate)
        }

        guard let selection, isReady, supported else { return }

        let kept = activities.first { $0.id == plan.keptActivityID }
        let content = ActivityContent(
            state: Self.contentState(for: selection),
            staleDate: selection.isOnline
                ? now.addingTimeInterval(Self.activeStaleInterval)
                : now
        )

        if let kept, plan.shouldUpdateKeptActivity {
            await kept.update(content)
        } else if plan.shouldCreate {
            do {
                _ = try Activity.request(
                    attributes: SessionActivityAttributes(sessionID: selection.sessionID),
                    content: content,
                    pushType: nil
                )
            } catch {
                // ActivityKit failures must not break chat sync.
            }
        }
    }

    func signOut() async {
        await endAllImmediately()
        isReady = false
    }

    func appTeardown() async {
        await endAllImmediately()
        isReady = false
    }

    nonisolated static func contentState(
        for selection: SessionActivitySelection
    ) -> SessionActivityAttributes.ContentState {
        let machine = selection.machineName.trimmingCharacters(in: .whitespacesAndNewlines)
        return SessionActivityAttributes.ContentState(
            status: selection.isOnline ? selection.status : .hostOffline,
            sessionName: String(
                selection.sessionName.trimmingCharacters(in: .whitespacesAndNewlines).prefix(64)
            ),
            harnessID: selection.harnessID,
            harnessTitle: selection.harnessTitle.isEmpty
                ? SessionActivityPresentation.harnessTitle(selection.harnessID)
                : selection.harnessTitle,
            machineName: machine.isEmpty ? "" : String(machine.prefix(64)),
            liveCount: max(0, selection.liveCount),
            activeSpaces: Array(
                selection.activeSpaces.prefix(SessionActivityPresentation.maxLockScreenSpaces)
            ),
            activeSpaceCount: max(0, selection.activeSpaceCount),
            sessionCount: max(0, selection.sessionCount)
        )
    }

    private func endAllImmediately() async {
        for activity in Activity<SessionActivityAttributes>.activities {
            await end(activity, dismissalPolicy: .immediate)
        }
    }

    private func end(
        _ activity: Activity<SessionActivityAttributes>,
        dismissalPolicy: ActivityUIDismissalPolicy
    ) async {
        await activity.end(
            ActivityContent(state: activity.content.state, staleDate: Date()),
            dismissalPolicy: dismissalPolicy
        )
    }
}
