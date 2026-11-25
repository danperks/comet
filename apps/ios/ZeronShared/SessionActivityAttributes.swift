// Live Activity attributes + lock-screen copy. Local ActivityKit only, public
// presentation fields, no tokens / addresses / timestamps / host metrics.
// Compiled into the app and the widget extension.

import ActivityKit
import Foundation

enum SessionActivityStatus: String, Codable, Hashable, Sendable {
    case working
    case awaitingInput
    case hostOffline

    var title: String {
        switch self {
        case .working: "Working"
        case .awaitingInput: "Needs a reply"
        case .hostOffline: "Host offline"
        }
    }
}

/// One project in the cluster, drawn as the app draws it: the project's
/// monogram in its palette tone (`ProjectTile`). An id, a letter and a palette
/// slot — never the folder name, which is user data a locked screen must not
/// show.
struct SessionActivitySpace: Codable, Hashable, Sendable, Identifiable {
    var id: String
    var initial: String
    /// Stable palette slot (`ProjectRef.colorIndex`), see `ZeronProjectTone`.
    var colorIndex: Int = 0
    /// This project has a session waiting on the user, not just working. Orders
    /// the cluster and names it for VoiceOver; the discs themselves are plain.
    var awaitingInput: Bool
    /// Nothing here is running any more: every session in this project has
    /// finished. Its disc stays in the cluster — a finished run is the result
    /// you went to the phone to see — and reads the same as the rest.
    var finished: Bool = false

    static func initial(of name: String) -> String {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let first = trimmed.first(where: { $0.isLetter || $0.isNumber }) else { return "•" }
        return String(first).uppercased()
    }
}

struct SessionActivityAttributes: ActivityAttributes, Sendable {
    struct ContentState: Codable, Hashable, Sendable {
        var status: SessionActivityStatus
        var sessionName: String = ""
        var harnessID: String = ""
        var harnessTitle: String = ""
        var machineName: String = ""
        /// Live working + awaiting sessions, including this one. Count only —
        /// other titles stay off the lock screen.
        var liveCount: Int = 0
        /// Projects with recent activity — running, awaiting, or just finished —
        /// most urgent first, capped at `maxLockScreenSpaces`. The Dynamic
        /// Island draws the first `maxCompactSpaces` of these; the lock screen,
        /// which has the room, draws the lot.
        var activeSpaces: [SessionActivitySpace] = []
        /// How many such projects there are in total, which may exceed
        /// `activeSpaces.count`.
        var activeSpaceCount: Int = 0
        /// Sessions with recent activity. Nothing draws it — it decides whether
        /// a tap has one unambiguous session to open.
        var sessionCount: Int = 0

        var displaySessionName: String {
            let trimmed = sessionName.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty { return trimmed }
            let harness = harnessTitle.trimmingCharacters(in: .whitespacesAndNewlines)
            return harness.isEmpty ? "Session" : harness
        }
    }

    /// The headline chat's id.
    let sessionID: String
}

enum SessionActivityPresentation {
    static let brand = "Zeron"

    /// Circles the compact trailing region can hold before it collides with the
    /// camera. Three 16pt discs overlapping by 5pt is already at the edge of
    /// the budget on the narrowest Dynamic Island.
    static let maxCompactSpaces = 3

    /// Circles the lock screen banner can hold. It draws the same cluster as
    /// the pill, but across the full width of the banner rather than the sliver
    /// beside the camera, so it can afford twice as many before the overflow
    /// count takes over.
    static let maxLockScreenSpaces = 6

    static func statusTitle(for state: SessionActivityAttributes.ContentState) -> String {
        state.status.title
    }

    /// The chat tapping the activity opens, or nil to just open the app.
    ///
    /// The banner is a cluster of everything that wants attention, and a
    /// cluster has no one destination: picking the headline for it would drop
    /// the user into a chat they did not aim at and bury the others behind a
    /// back button. So only an activity covering exactly one session — the one
    /// thing it could have meant — opens it directly.
    static func tapChatId(
        for state: SessionActivityAttributes.ContentState,
        sessionID: String
    ) -> String? {
        guard state.sessionCount <= 1, !sessionID.isEmpty else { return nil }
        return sessionID
    }

    /// VoiceOver reads the banner as one label. The banner is the mark and the
    /// discs, so the label is the brand and what the discs stand for — the
    /// count first, because that is the thing a glance at them gives you.
    static func lockScreenAccessibilityLabel(
        for state: SessionActivityAttributes.ContentState
    ) -> String {
        guard !state.activeSpaces.isEmpty else {
            return visibleText(for: state).joined(separator: ", ")
        }
        var parts = [brand]
        if let live = liveCountLabel(state.liveCount) { parts.append(live) }
        if let projects = activeSpacesLabel(state.activeSpaceCount) { parts.append(projects) }
        if state.activeSpaces.contains(where: \.awaitingInput) {
            parts.append(SessionActivityStatus.awaitingInput.title)
        }
        return parts.joined(separator: ", ")
    }

    static func visibleText(for state: SessionActivityAttributes.ContentState) -> [String] {
        var parts = [brand, state.displaySessionName]
        let machine = state.machineName.trimmingCharacters(in: .whitespacesAndNewlines)
        if !machine.isEmpty { parts.append(machine) }
        parts.append(statusTitle(for: state))
        if let live = liveCountLabel(state.liveCount) { parts.append(live) }
        if let projects = activeSpacesLabel(state.activeSpaceCount) { parts.append(projects) }
        return parts
    }

    static func activeSpacesLabel(_ count: Int) -> String? {
        switch count {
        case ..<1: nil
        case 1: "1 project"
        default: "\(count) projects"
        }
    }

    /// How many projects the circles could not show.
    static func hiddenSpaceCount(shown: Int, total: Int) -> Int {
        max(0, total - shown)
    }

    static func liveCountLabel(_ count: Int) -> String? {
        switch count {
        case ..<1: nil
        case 1: "1 live"
        default: "\(count) live"
        }
    }

    static func compactLiveCount(_ count: Int) -> String? {
        switch count {
        case ..<1: nil
        case 1...9: String(count)
        default: "9+"
        }
    }

    static func collapsedVisibleText(
        for state: SessionActivityAttributes.ContentState
    ) -> [String] {
        [brand, statusTitle(for: state)]
            + [compactLiveCount(state.liveCount)].compactMap { $0 }
            + [activeSpacesLabel(state.activeSpaceCount)].compactMap { $0 }
    }

    static func collapsedAccessibilityLabel(
        for state: SessionActivityAttributes.ContentState
    ) -> String {
        collapsedVisibleText(for: state).joined(separator: ", ")
    }

    /// Fallback when the row carries no harness label (the extension cannot
    /// see the app's harness catalog).
    static func harnessTitle(_ id: String) -> String {
        switch id {
        case "claude-code", "claude": return "Claude"
        case "codex": return "Codex"
        case "cursor": return "Cursor"
        case "grok": return "Grok"
        case "hermes": return "Hermes"
        case "pi": return "Pi"
        case "mock": return "Mock"
        default:
            let trimmed = id.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? "Session" : trimmed
        }
    }

    static func harnessSymbol(_ id: String) -> String {
        switch id {
        case "claude-code", "claude": "sparkles"
        case "codex": "circle.hexagongrid"
        case "cursor": "cursorarrow"
        case "grok", "hermes": "bolt"
        default: "terminal"
        }
    }
}
