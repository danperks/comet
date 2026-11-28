// Control Center / Lock Screen / Shortcuts intents. Compiled into the app and
// the widget extension (controls need the type in both). `openAppWhenRun`
// brings Zeron forward; `perform()` records a pending action the app applies
// when it becomes active, and pokes it directly when the intent runs in the
// app's own process.
//
// The type names are the intents' persisted identity: renaming one breaks the
// Shortcuts built on it.

import AppIntents
import Foundation

enum ZeronQuickAction: String, Equatable, Sendable {
    case home
    case liveSession
    case newChat

    static let defaultsKey = "zeronQuickAction"
    static let posted = Notification.Name("zeron.quickAction")

    func store(in defaults: UserDefaults = ZeronAppGroup.defaults) {
        defaults.set(rawValue, forKey: Self.defaultsKey)
        NotificationCenter.default.post(name: Self.posted, object: nil)
    }

    static func consume(from defaults: UserDefaults = ZeronAppGroup.defaults) -> ZeronQuickAction? {
        guard let raw = defaults.string(forKey: defaultsKey) else { return nil }
        defaults.removeObject(forKey: defaultsKey)
        return ZeronQuickAction(rawValue: raw)
    }
}

struct OpenZeronHomeIntent: AppIntent {
    static let title: LocalizedStringResource = "Open Zeron"
    static var openAppWhenRun: Bool { true }
    static let description = IntentDescription("Opens Zeron.")

    func perform() async throws -> some IntentResult {
        ZeronQuickAction.home.store()
        return .result()
    }
}

struct OpenLiveSessionIntent: AppIntent {
    static let title: LocalizedStringResource = "Open Live Session"
    static var openAppWhenRun: Bool { true }
    static let description = IntentDescription("Jumps to a session that is working or waiting for you.")

    func perform() async throws -> some IntentResult {
        ZeronQuickAction.liveSession.store()
        return .result()
    }
}

struct StartNewChatIntent: AppIntent {
    static let title: LocalizedStringResource = "New Zeron Chat"
    static var openAppWhenRun: Bool { true }
    static let description = IntentDescription("Starts a new chat.")

    func perform() async throws -> some IntentResult {
        ZeronQuickAction.newChat.store()
        return .result()
    }
}
