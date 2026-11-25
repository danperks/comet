// Opens `zeron://open/chat/<id>` links (ZeronDeepLink, in ZeronShared).
// Anything that wants to open a chat (the scene's URL contexts, a
// notification tap, a widget or Live Activity tap) hands the router a link;
// it opens the chat through the root's AppRouter once the chat row has synced.

import UIKit

/// The chat a link asked for, held until the registry knows it (a cold launch
/// from a link lands before the first sync) and a signed-in root can open it.
@MainActor
final class DeepLinkRouter {
    static let shared = DeepLinkRouter()

    private(set) var pendingChatId: String?
    private weak var app: AppModel?
    private weak var window: UIWindow?
    private var observation: AnyObject?

    /// Bind to the scene's model and window, and take the links the app was
    /// launched with.
    func attach(app: AppModel, window: UIWindow?, urls: Set<UIOpenURLContext>) {
        self.app = app
        self.window = window
        observation = app.observe { [weak self] in self?.route() }
        urls.forEach { open($0.url) }
    }

    /// True when `url` was a conversation link (and is now pending).
    @discardableResult
    func open(_ url: URL) -> Bool {
        if SelfHostPairLink.open(url, app: app, window: window) { return true }
        guard let link = ZeronDeepLink.parse(url) else { return false }
        pendingChatId = link.chatId
        DispatchQueue.main.async { [weak self] in self?.route() }
        return true
    }

    /// The pending chat, cleared, once `known` says it exists.
    func take(ifKnown known: (String) -> Bool) -> String? {
        guard let id = pendingChatId, known(id) else { return nil }
        pendingChatId = nil
        return id
    }

    private func route() {
        guard let app, let router = window?.rootViewController as? AppRouter,
              let id = take(ifKnown: { app.row($0) != nil }) else { return }
        router.openSession(id)
    }
}
