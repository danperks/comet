import Foundation

/// Account-scoped transcript density (Summary / In progress / Full / Expanded):
/// how much of a turn's tool calls and thinking a transcript shows.
///
/// The account keeps the synced value on `preferences/transcript` in
/// `RegistryDoc`; each device also caches the last known value in
/// `UserDefaults` so open transcripts lay out immediately before the workspace
/// syncs.
enum TranscriptDensitySettings {
    static let didChange = Notification.Name("ZeronTranscriptDensityChanged")
    static let defaultsKey = "transcriptDensity"

    /// The four levels in desktop picker order.
    static let allLevels: [TranscriptDensity] = [.summary, .inProgress, .full, .expanded]

    static func key(_ level: TranscriptDensity) -> String {
        switch level {
        case .summary: "compact"
        case .inProgress: "in-progress"
        case .full: "default"
        case .expanded: "detailed"
        }
    }

    static func fromKey(_ raw: String?) -> TranscriptDensity? {
        switch raw?.trimmingCharacters(in: .whitespacesAndNewlines) {
        case "compact": .summary
        case "in-progress": .inProgress
        case "default": .full
        case "detailed": .expanded
        default: nil
        }
    }

    static func load(from defaults: UserDefaults = .standard) -> TranscriptDensity {
        fromKey(defaults.string(forKey: defaultsKey)) ?? .full
    }

    static func save(_ level: TranscriptDensity, to defaults: UserDefaults = .standard) {
        defaults.set(key(level), forKey: defaultsKey)
    }

    /// Cached local value read by transcripts on init and when `didChange` fires.
    static var current: TranscriptDensity {
        get { load() }
        set { applyLocal(newValue) }
    }

    /// Persist locally and notify open transcripts without writing back to the
    /// synced registry (used both for local picks and for remote updates).
    static func applyLocal(
        _ level: TranscriptDensity,
        defaults: UserDefaults = .standard,
        center: NotificationCenter = .default
    ) {
        save(level, to: defaults)
        center.post(name: didChange, object: nil)
    }

    static func apply(to engine: TranscriptView) {
        engine.setDensity(density: current)
    }

    /// Exact desktop title (`apps/zgx/ui/locales/en.json` `appearance.density.*`).
    static func label(_ level: TranscriptDensity) -> String {
        switch level {
        case .summary: "Summary"
        case .inProgress: "In progress"
        case .full: "Full"
        case .expanded: "Expanded"
        }
    }

    /// Exact desktop description (`apps/zgx/ui/locales/en.json` `appearance.density.*_description`).
    static func description(_ level: TranscriptDensity) -> String {
        switch level {
        case .summary: "Each turn's work folds into one summary line."
        case .inProgress: "Groups stay closed, and a trailing group shows its live or last tool."
        case .full: "Tools fold into groups, and the latest one stays open."
        case .expanded: "Every group opens, with thinking and tool output expanded."
        }
    }

    enum SyncAction: Equatable {
        case apply(TranscriptDensity)
        case seed(TranscriptDensity)
        case none
    }

    /// Reconciliation rules matching desktop `forge_density_rules.sync`:
    /// - When the account holds a level that differs from `local`, apply it
    ///   locally without echoing back.
    /// - When the account holds none (`nil`), the workspace has synced, we
    ///   haven't seeded yet, and `local != .full`, seed the account once.
    static func syncAction(
        remote: TranscriptDensity?,
        local: TranscriptDensity,
        synced: Bool,
        alreadySeeded: Bool
    ) -> SyncAction {
        if let remote {
            return remote != local ? .apply(remote) : .none
        }
        if synced && !alreadySeeded && local != .full {
            return .seed(local)
        }
        return .none
    }
}
