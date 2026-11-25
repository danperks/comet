// Pure planner + picker for Live Activities: one activity, created only while
// something is actually happening, no APNs.

import Foundation

struct SessionActivitySelection: Equatable, Sendable {
    var sessionID: String
    var status: SessionActivityStatus
    var sessionName: String = ""
    var harnessID: String = ""
    var harnessTitle: String = ""
    var machineName: String = ""
    var liveCount: Int = 0
    /// Projects with recent activity, most urgent first, already capped to what
    /// the banner can draw.
    var activeSpaces: [SessionActivitySpace] = []
    /// Total projects with recent activity, which may exceed
    /// `activeSpaces.count`.
    var activeSpaceCount: Int = 0
    /// Total sessions with recent activity, drawn by nothing — it decides
    /// whether a tap has one unambiguous session to open.
    var sessionCount: Int = 0
    /// Host of this session is reachable.
    var isOnline: Bool
}

struct SessionActivityCandidate: Equatable, Sendable {
    var chatID: String
    var title: String
    var harnessID: String
    /// The row's harness label; empty falls back to
    /// `SessionActivityPresentation.harnessTitle`.
    var harnessTitle: String = ""
    var machineName: String
    var awaitingInput: Bool
    var isOnline: Bool
    var updatedAt: Int64
    /// Project this session runs in, when it has one. Sessions started outside
    /// a project still count as live but contribute no circle.
    var spaceID: String = ""
    var spaceName: String = ""
    var spaceColorIndex: Int = 0
    /// Still running, or waiting on a reply. A finished session is passed in
    /// too so its project keeps a circle, but it never starts an activity and
    /// never headlines one — otherwise a finished workspace would hold a Live
    /// Activity on the lock screen indefinitely.
    var isLive: Bool = true
}

struct ExistingSessionActivity: Equatable, Sendable {
    var activityID: String
    var sessionID: String
}

struct SessionActivityPlan: Equatable, Sendable {
    var keptActivityID: String?
    var activityIDsToEnd: [String]
    var shouldCreate: Bool
    var shouldUpdateKeptActivity: Bool
}

enum SessionActivityPlanner {
    static func makePlan(
        enabled: Bool,
        supported: Bool,
        ready: Bool,
        selection: SessionActivitySelection?,
        existing: [ExistingSessionActivity]
    ) -> SessionActivityPlan {
        guard enabled, supported, ready, let selection else {
            return SessionActivityPlan(
                keptActivityID: nil,
                activityIDsToEnd: existing.map(\.activityID),
                shouldCreate: false,
                shouldUpdateKeptActivity: false
            )
        }

        let matching = existing.filter { $0.sessionID == selection.sessionID }
        let kept = matching.first?.activityID
        let toEnd = existing.compactMap { activity in
            activity.activityID == kept ? nil : activity.activityID
        }
        return SessionActivityPlan(
            keptActivityID: kept,
            activityIDsToEnd: toEnd,
            shouldCreate: selection.isOnline && kept == nil,
            shouldUpdateKeptActivity: kept != nil
        )
    }
}

enum SessionActivitySelector {
    /// The most urgent live session (awaiting first, then working), most
    /// recently updated. Machine online/offline never starts an activity —
    /// that is too chatty.
    ///
    /// Finished sessions rank last and are not eligible to be picked: with
    /// nothing live there is no activity at all, so the lock screen clears when
    /// the work does.
    static func select(candidates: [SessionActivityCandidate]) -> SessionActivitySelection? {
        let ranked = candidates.sorted { a, b in
            if a.isLive != b.isLive { return a.isLive }
            if a.awaitingInput != b.awaitingInput { return a.awaitingInput }
            if a.updatedAt != b.updatedAt { return a.updatedAt > b.updatedAt }
            return a.chatID < b.chatID
        }
        let live = ranked.filter(\.isLive)
        guard let best = live.first else { return nil }
        let spaces = activeSpaces(in: ranked)
        let harnessTitle = best.harnessTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        return SessionActivitySelection(
            sessionID: best.chatID,
            status: best.isOnline
                ? (best.awaitingInput ? .awaitingInput : .working)
                : .hostOffline,
            sessionName: String(best.title.trimmingCharacters(in: .whitespacesAndNewlines).prefix(64)),
            harnessID: best.harnessID,
            harnessTitle: harnessTitle.isEmpty
                ? SessionActivityPresentation.harnessTitle(best.harnessID)
                : String(harnessTitle.prefix(32)),
            machineName: String(best.machineName.trimmingCharacters(in: .whitespacesAndNewlines).prefix(64)),
            liveCount: live.count,
            activeSpaces: Array(spaces.prefix(SessionActivityPresentation.maxLockScreenSpaces)),
            activeSpaceCount: spaces.count,
            sessionCount: ranked.count,
            isOnline: best.isOnline
        )
    }

    /// One entry per project with recent activity, in the order the candidates
    /// were already ranked — so the most urgent project leads, and a project
    /// with any awaiting session is marked as awaiting. A project counts as
    /// finished only when none of its sessions is still live, so one running
    /// chat keeps its circle in the running state.
    ///
    /// `candidates` is expected pre-sorted by `select`. Sessions with no
    /// project are skipped: they are still live, they just have no project to
    /// draw.
    static func activeSpaces(
        in candidates: [SessionActivityCandidate]
    ) -> [SessionActivitySpace] {
        var order: [String] = []
        var byID: [String: SessionActivitySpace] = [:]
        for candidate in candidates where !candidate.spaceID.isEmpty {
            if var existing = byID[candidate.spaceID] {
                existing.awaitingInput = existing.awaitingInput || candidate.awaitingInput
                existing.finished = existing.finished && !candidate.isLive
                byID[candidate.spaceID] = existing
                continue
            }
            order.append(candidate.spaceID)
            byID[candidate.spaceID] = SessionActivitySpace(
                id: candidate.spaceID,
                initial: SessionActivitySpace.initial(of: candidate.spaceName),
                colorIndex: candidate.spaceColorIndex,
                awaitingInput: candidate.awaitingInput,
                finished: !candidate.isLive
            )
        }
        return order.compactMap { byID[$0] }
    }

    static func liveSessionID(in candidates: [SessionActivityCandidate]) -> String? {
        select(candidates: candidates)?.sessionID
    }
}
