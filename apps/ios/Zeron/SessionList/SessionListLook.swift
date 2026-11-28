import UIKit

/// How session rows are drawn, from the account's session-list choices
/// (shared with the desktop sidebar's View menu). Carried on every row's
/// view model, so a change made on any device redraws the rows here.
///
/// The desktop's Remote icon switch has no counterpart: every session on a
/// phone is hosted by another machine.
struct SessionRowLook: Hashable {
    var compact = false
    var statusDot = false
    var titleFirst = true
    var showHarness = true
    var showProjectIcon = true
    var showProjectLabel = true
    var showMachineLabel = false
    var showBranch = true
    var showPullRequest = true
    var showActivity = true
    /// Side chats render under their parent. The list asks the core, which
    /// returns none when this is off.
    var showSideChats = true

    init() {}

    init(_ d: SessionListDisplayView) {
        compact = d.compact
        statusDot = d.statusDot
        titleFirst = d.titleFirst
        showHarness = d.showHarness
        showProjectIcon = d.showProjectIcon
        showProjectLabel = d.showProjectLabel
        showMachineLabel = d.showMachineLabel
        showBranch = d.showBranch
        showPullRequest = d.showPullRequest
        showActivity = d.showActivity
        showSideChats = d.showSideChats
    }

    /// The look rows are built with; refreshed with each workspace snapshot
    /// (main thread only).
    nonisolated(unsafe) static var current = SessionRowLook()
}

/// A group of the front page's recent sessions (Organize).
struct SessionGroupVM: Equatable {
    let id: String
    var label: String
    var collapsedByDefault: Bool
    var sessions: [SessionRowVM]
}

enum SessionListLook {
    /// Read the account's choices before rows are built from a snapshot.
    static func refresh(_ client: CoreClient) {
        SessionRowLook.current = SessionRowLook(client.sessionListDisplay())
    }

    private static let seenKey = "sessionGroupsSeen"

    /// The front page's sections for the recent groups. A group that starts
    /// folded (Last updated's older buckets) folds the first time it shows;
    /// after that the user's choice stands.
    static func sections(_ app: AppModel, headerless: Bool, collapsed: inout Set<String>) -> [(id: String, header: String?, folders: [FolderRowVM], sessions: [SessionRowVM])] {
        var seen = Set(UserDefaults.standard.stringArray(forKey: seenKey) ?? [])
        var folded = false
        for group in app.frontPage.groups where group.collapsedByDefault && seen.insert(group.id).inserted {
            collapsed.insert(group.id)
            folded = true
        }
        if folded {
            UserDefaults.standard.set(Array(seen), forKey: seenKey)
            UserDefaults.standard.set(Array(collapsed), forKey: "collapsedSections")
        }
        // One list reads as before: Recent, untitled when nothing sits above it.
        let groups = app.frontPage.groups.isEmpty
            ? [SessionGroupVM(id: "recent", label: "Recent", collapsedByDefault: false, sessions: [])]
            : app.frontPage.groups
        return groups.map { group in
            let sessions = nested(group.sessions) { app.listedSideChats(of: $0) }
            return (group.id, group.id == "recent" && headerless ? nil : group.label, [], sessions)
        }
    }

    /// Direct side chats under each top-level row. Grandchildren stay out:
    /// `children` is only asked for a row that is itself at depth 0.
    static func nested(_ sessions: [SessionRowVM], children: (String) -> [SessionRowVM]) -> [SessionRowVM] {
        var out: [SessionRowVM] = []
        out.reserveCapacity(sessions.count)
        for vm in sessions {
            out.append(vm)
            guard vm.depth == 0 else { continue }
            out.append(contentsOf: children(vm.id))
        }
        return out
    }
}

extension AppModel {
    func setSessionList(_ patch: SessionListPatch) {
        guard let client else { return }
        do {
            try client.setSessionListDisplay(patch: patch)
        } catch {
            NSLog("session list write failed: \(error)")
        }
    }
}
