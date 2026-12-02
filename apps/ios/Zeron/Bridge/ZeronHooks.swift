// Where Zeron's own iOS features attach to upstream screens. Upstream calls
// these from launch, the scene, the Sessions page (its groups and row taps),
// a session's viewDidLoad and a session's ⋯ menu; a feature adds its line
// here, not there, and owns the lifetime of whatever it attaches.

import UIKit

@MainActor
enum ZeronHooks {
    /// Once per launch, from the app delegate's didFinishLaunching.
    static func didFinishLaunching() {
        AgentNotifyCenter.shared.install()
    }

    /// Once per scene, after its window is visible.
    static func attach(app: AppModel, window: UIWindow) {
        AgentNotifyCenter.shared.attach(app: app)
        WidgetCoordinator.shared.attach(app: app, window: window)
        ScreenSharePresenter.shared.attach(app: app, window: window)
        // `-keepawake`: the screen stays on while the app is in front, so a
        // device profile can run unattended (docs/ios-energy-profile-2026-11-pass4.md).
        if ProcessInfo.processInfo.arguments.contains("-keepawake") {
            UIApplication.shared.isIdleTimerDisabled = true
        }
    }

    /// Extra groups for the Sessions page, before Recent.
    /// Machines moved to the devices sheet (`DevicesSheet`, the front page's
    /// computer button), so nothing joins the list today.
    static func homeSections(_ app: AppModel) -> [(id: String, header: String?, folders: [FolderRowVM], sessions: [SessionRowVM])] {
        []
    }

    /// A Sessions-page row one of ours put there; true when it was handled.
    static func openHomeRow(_ id: String, from controller: UIViewController, app: AppModel) -> Bool {
        MachinesHome.open(id, from: controller, app: app)
    }
}

@MainActor
enum ZeronSessionHooks {
    /// From the session's viewDidLoad. `composer` is the controller's own.
    static func attach(_ controller: UIViewController, chatId: String, app: AppModel, composer: ComposerBar) {
        SecureInputPresenter.attach(controller, chatId: chatId, app: app)
        SleepPresenter.attach(controller, chatId: chatId, app: app, composer: composer)
        TurnRecoveryPresenter.attach(controller, chatId: chatId, app: app, composer: composer)
        ComposerPills.attach(controller, chatId: chatId, app: app, composer: composer)
        SlashMenuPresenter.attach(controller, chatId: chatId, app: app, composer: composer)
        // A Cursor Cloud agent or bot has no host: no screen, files or Agent button.
        if CursorCloud.isSession(chatId, row: app.row(chatId)) { return }
        ScreenShareEntry.attach(controller, chatId: chatId, app: app)
        FileBrowserEntry.attach(controller, chatId: chatId, app: app, composer: composer)
        AgentEntry.attach(controller, chatId: chatId, app: app)
    }

    /// Chats whose queue tray is folded into its pill. A row being edited
    /// stays open; the session asks before it hides the tray.
    private static var foldedQueues = Set<String>()

    static func queueFolded(_ chatId: String) -> Bool { foldedQueues.contains(chatId) }

    static func setQueueFolded(_ chatId: String, _ folded: Bool) {
        if folded { foldedQueues.insert(chatId) } else { foldedQueues.remove(chatId) }
    }

    /// Extra entries for the session's ⋯ menu, after upstream's.
    static func menuItems(_ controller: UIViewController, chatId: String, app: AppModel) -> [UIMenuElement] {
        if CursorCloud.isSession(chatId, row: app.row(chatId)) { return [] }
        return PlanPresenter.menuItems(controller, chatId: chatId, app: app)
            + GitEntry.menuItems(controller, chatId: chatId, app: app)
            + controller.sessionVoiceMenuItems(app: app)
            + ScreenShareEntry.menuItems(controller, chatId: chatId, app: app)
    }

    /// Remote Desktop bar button when the chat's Mac can share. Nil otherwise.
    /// Tap opens the viewer; press and hold starts Picture in Picture.
    static func screenBarItem(_ controller: UIViewController) -> UIBarButtonItem? {
        ScreenShareEntry.barItem(controller)
    }

    /// Agent bar button on an Agent's coordinator chat. Nil otherwise.
    static func agentBarItem(_ controller: UIViewController) -> UIBarButtonItem? {
        AgentEntry.barItem(controller)
    }
}
