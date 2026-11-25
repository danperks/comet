// Agent `notify_user` pings on the phone, as local notifications.
//
// The core watches the registry's relay row (`agentNotify/latest`) and hands
// over each ping this device should show — fresh, from another device, not
// shown before (`CoreClient.watchAgentPings`, crates/client/src/client/
// agent_notify.rs). This posts it. Session done / needs-you / failed alerts
// are upstream's APNs pushes (`PushNotifications`); a ping is shaped like one
// of those (same `chatId` + `category` payload, same one-per-chat identifier,
// so a push and a ping for a chat replace each other rather than stack),
// obeys the same master switch and permission, and a tap goes through
// upstream's routing. No APNs of its own: it rings only while iOS lets the
// app run.

import UIKit
import UserNotifications

@MainActor
final class AgentNotifyCenter: NSObject, UNUserNotificationCenterDelegate {
    static let shared = AgentNotifyCenter()

    nonisolated static let chatIdInfoKey = "chatId"
    /// The `category` a ping carries, beside upstream's done / input / failed.
    nonisolated static let category = "agent"
    private static let lastShownDefaultsKey = "agentNotify.lastShownKey"

    private weak var app: AppModel?
    private var observation: AnyObject?
    private weak var watchedClient: CoreClient?
    private var watch: AgentPingWatch?
    /// Upstream's delegate (`PushNotifications`), which gets everything but
    /// a ping's foreground presentation.
    private(set) nonisolated(unsafe) weak var upstream: UNUserNotificationCenterDelegate?

    /// Stand in front of upstream's delegate, which is set at launch and again
    /// when a scene connects; both hooks run right after those.
    func install() {
        let center = UNUserNotificationCenter.current()
        if let current = center.delegate, current !== self { upstream = current }
        center.delegate = self
    }

    /// Follow the scene's account: a new client (sign-in, another account)
    /// gets a new watch; signing out stops it.
    func attach(app: AppModel) {
        install()
        self.app = app
        observation = app.observe { [weak self] in self?.sync() }
        sync()
    }

    private func sync() {
        let client = app?.client
        guard client !== watchedClient || (client != nil && watch == nil) else { return }
        watch?.cancel()
        watch = nil
        watchedClient = client
        guard let client else { return }
        let last = UserDefaults.standard.string(forKey: Self.lastShownDefaultsKey)
        watch = client.watchAgentPings(lastShownKey: last, sink: PingSink { ping in
            DispatchQueue.main.async { AgentNotifyCenter.shared.show(ping) }
        })
    }

    private func show(_ ping: AgentPing) {
        UserDefaults.standard.set(ping.key, forKey: Self.lastShownDefaultsKey)
        Task { await Self.post(ping) }
    }

    /// Notifications switched off in Settings silence pings too. Permission is
    /// asked on the first ping if no session start asked already.
    private static func post(_ ping: AgentPing) async {
        let push = PushNotifications.shared
        guard push.enabled, await push.requestPermission() else { return }
        try? await UNUserNotificationCenter.current().add(request(for: ping))
    }

    static func request(for ping: AgentPing) -> UNNotificationRequest {
        let content = UNMutableNotificationContent()
        content.title = ping.title
        content.body = ping.body
        if ping.highUrgency { content.sound = .default }
        content.userInfo = ["category": category]
        var identifier = "agent-notify-\(ping.key)"
        if let chatId = ping.chatId {
            content.userInfo[chatIdInfoKey] = chatId
            content.threadIdentifier = chatId
            // The edge's apns-collapse-id, which becomes the request id.
            identifier = chatId
        }
        return UNNotificationRequest(identifier: identifier, content: content, trigger: nil)
    }

    nonisolated static func isPing(_ notification: UNNotification) -> Bool {
        notification.request.content.userInfo["category"] as? String == category
    }

    /// The agent asked for attention explicitly: a ping shows in the
    /// foreground too. Everything else is upstream's call (quiet in the app).
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                            willPresent notification: UNNotification,
                                            withCompletionHandler completionHandler: @escaping @Sendable (UNNotificationPresentationOptions) -> Void) {
        if Self.isPing(notification) {
            completionHandler([.banner, .list, .sound])
        } else if upstream?.userNotificationCenter?(center, willPresent: notification,
                                                     withCompletionHandler: completionHandler) == nil {
            completionHandler([])
        }
    }

    /// Taps open the chat through upstream's routing (cold launch included).
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                            didReceive response: UNNotificationResponse,
                                            withCompletionHandler completionHandler: @escaping @Sendable () -> Void) {
        if upstream?.userNotificationCenter?(center, didReceive: response,
                                             withCompletionHandler: completionHandler) == nil {
            completionHandler()
        }
    }
}

/// Pings arrive on a core thread.
private final class PingSink: AgentPingSink, @unchecked Sendable {
    private let handler: (AgentPing) -> Void

    init(_ handler: @escaping (AgentPing) -> Void) {
        self.handler = handler
    }

    func onPing(ping: AgentPing) {
        handler(ping)
    }
}
