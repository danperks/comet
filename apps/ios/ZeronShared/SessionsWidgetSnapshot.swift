// What the home-screen widget draws, written by the app into the App Group
// container and read by the extension (which has no core of its own). The
// app rewrites it when its front page changes and asks WidgetKit to reload.

import Foundation

struct SessionsWidgetSnapshot: Codable, Equatable, Sendable {
    enum Status: String, Codable, Sendable {
        case awaiting
        case working
        case done
        case errored
        case idle

        var title: String? {
            switch self {
            case .awaiting: "Needs a reply"
            case .working: "Working"
            case .done: "Done"
            case .errored: "Error"
            case .idle: nil
            }
        }

        var isLive: Bool { self == .awaiting || self == .working }

        fileprivate var rank: Int {
            switch self {
            case .awaiting: 0
            case .working: 1
            case .done: 2
            case .errored: 3
            case .idle: 4
            }
        }
    }

    struct Session: Codable, Equatable, Sendable, Identifiable {
        var id: String
        var title: String
        /// The project tile's letter ("H" for a project-less session, as in
        /// the app's lists).
        var initial: String
        /// Palette slot, see `ZeronProjectTone`.
        var colorIndex: Int
        var status: Status
        var updatedAt: Date
    }

    static let widgetKind = "dev.cometnative.Zeron.widgets.sessions"
    /// Rows the largest family draws.
    static let limit = 6

    /// Most urgent first, capped at `limit`.
    var sessions: [Session]
    /// Working + awaiting, across everything passed in (not just the rows kept).
    var liveCount: Int
    var awaitingCount: Int

    /// Rank what needs the user first (awaiting, then working, then finished
    /// and unread), then recency, and keep what the widget can draw.
    static func make(_ sessions: [Session], limit: Int = limit) -> SessionsWidgetSnapshot {
        var seen = Set<String>()
        let unique = sessions.filter { seen.insert($0.id).inserted }
        let ranked = unique.sorted { a, b in
            if a.status.rank != b.status.rank { return a.status.rank < b.status.rank }
            if a.updatedAt != b.updatedAt { return a.updatedAt > b.updatedAt }
            return a.id < b.id
        }
        return SessionsWidgetSnapshot(
            sessions: Array(ranked.prefix(max(0, limit))),
            liveCount: unique.filter(\.status.isLive).count,
            awaitingCount: unique.filter { $0.status == .awaiting }.count
        )
    }
}

/// The snapshot on disk. `directory` is the App Group container in both
/// processes; nil (an unsigned build) disables it.
struct SessionsWidgetStore {
    static let shared = SessionsWidgetStore(directory: ZeronAppGroup.containerURL)

    let directory: URL?

    var fileURL: URL? {
        directory?.appendingPathComponent("SessionsWidget.json", isDirectory: false)
    }

    func load() -> SessionsWidgetSnapshot? {
        guard let url = fileURL, let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode(SessionsWidgetSnapshot.self, from: data)
    }

    @discardableResult
    func save(_ snapshot: SessionsWidgetSnapshot) -> Bool {
        guard let directory, let url = fileURL,
              let data = try? JSONEncoder().encode(snapshot) else { return false }
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            try data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            return true
        } catch {
            return false
        }
    }

    /// Signing out takes the account's sessions off the home screen.
    func clear() {
        guard let url = fileURL else { return }
        try? FileManager.default.removeItem(at: url)
    }
}
