// Siri / Spotlight phrases for the quick-action intents (ZeronAppIntents).
// An AppShortcutsProvider has to live in the app bundle, not the extension.

import AppIntents

struct ZeronAppShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(
            intent: OpenZeronHomeIntent(),
            phrases: [
                "Open \(.applicationName) Home",
                "Open \(.applicationName)",
            ],
            shortTitle: "Zeron",
            // AppShortcut resolves SF Symbols only — custom symbols from the
            // asset catalog render blank here.
            systemImageName: "circle.hexagongrid.fill"
        )
        AppShortcut(
            intent: OpenLiveSessionIntent(),
            phrases: [
                "Open live \(.applicationName) session",
                "Open working \(.applicationName) chat",
            ],
            shortTitle: "Live session",
            systemImageName: "sparkles"
        )
        AppShortcut(
            intent: StartNewChatIntent(),
            phrases: [
                "New \(.applicationName) chat",
                "Start a \(.applicationName) session",
            ],
            shortTitle: "New chat",
            systemImageName: "plus.message"
        )
    }
}
