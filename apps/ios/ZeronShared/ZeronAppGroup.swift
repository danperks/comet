// The App Group the app and the widget extension share.

import Foundation

enum ZeronAppGroup {
    /// Must match `com.apple.security.application-groups` in both
    /// Zeron.entitlements and ZeronLiveActivity.entitlements.
    static let identifier = "group.dev.cometnative.Zeron"

    /// Nil when the build isn't signed with the group (unsigned simulator
    /// builds).
    static var containerURL: URL? {
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: identifier)
    }

    /// Defaults both processes see when the group is entitled; otherwise a
    /// per-process domain, which still works for anything the app writes and
    /// reads itself.
    static var defaults: UserDefaults {
        UserDefaults(suiteName: identifier) ?? .standard
    }
}
