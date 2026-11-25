// Ways into the Agent screen: a bar button on the Agent's coordinator chat,
// the Agents rows' context menu, and `-route agent:<id>[:segment]`.

import UIKit

@MainActor
enum AgentScreen {
    /// Present the Agent screen as a sheet over `controller`.
    static func present(agentId: String, segment: AgentViewController.Segment = .board, from controller: UIViewController, app: AppModel) {
        var top = controller
        while let next = top.presentedViewController, !next.isBeingDismissed { top = next }
        let screen = AgentViewController(app: app, agentId: agentId, segment: segment)
        let nav = UINavigationController(rootViewController: screen)
        nav.modalPresentationStyle = .pageSheet
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.large()]
            sheet.prefersGrabberVisible = true
        }
        controller.view.endEditing(true)
        top.present(nav, animated: true)
    }

    /// Open a chat (the coordinator, or a worker from the Board) in the
    /// session screen, closing the Agent sheet first when one is up.
    static func openChat(_ chatId: String, from controller: UIViewController) {
        let router = controller.view.window?.rootViewController as? AppRouter
        if let presenter = controller.navigationController?.presentingViewController {
            presenter.dismiss(animated: true) { router?.openSession(chatId) }
        } else {
            router?.openSession(chatId)
        }
    }

    /// `-route agent:<id>`, `agent:<id>:board|memory|settings`, or
    /// `new-agent`.
    static func route(_ route: String, from controller: UIViewController, app: AppModel) {
        if route == "new-agent" { return NewAgentViewController.present(from: controller, app: app) }
        let parts = route.split(separator: ":").map(String.init)
        guard parts.count >= 2 else { return }
        let segment = parts.count > 2 ? AgentViewController.Segment(name: parts[2]) ?? .board : .board
        present(agentId: parts[1], segment: segment, from: controller, app: app)
    }
}

/// Remake a coordinator: same home folder, a new chat that reads the old one.
@MainActor
enum AgentRefresh {
    private struct Reply: Decodable {
        let chatId: String
    }

    private static var inFlight: Set<String> = []

    static func start(agentId: String, deviceId: String, from controller: UIViewController, app: AppModel) {
        guard Self.inFlight.insert(agentId).inserted else { return }
        guard !app.isDemo, let relay = app.hostRelay(for: deviceId) else {
            Self.inFlight.remove(agentId)
            Toast.show("Refresh needs the Agent's computer.", in: controller.view.window)
            return
        }
        let window = controller.view.window
        Task { @MainActor in
            defer { Self.inFlight.remove(agentId) }
            do {
                let reply: Reply = try await relay.call(method: "RefreshAgent", params: ["agentId": agentId])
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                controller.router?.openSession(reply.chatId)
            } catch {
                Toast.show(
                    "Couldn't refresh: \(HostRelay.relayError(error, method: "RefreshAgent").localizedDescription)",
                    in: window
                )
            }
        }
    }
}

/// Rename an Agent the way a session is renamed: an alert with its name.
/// The Agent and its coordinator chat share one name, so this is the chat's
/// rename (`AppModel.renameAgent`): a write this device makes itself, which
/// the Agent's computer need not be online for.
@MainActor
enum AgentRename {
    /// The name to save for what was typed over `current`: trimmed, and nil
    /// when there is nothing to change. The core holds it to what an Agent
    /// may be called and says why when it refuses.
    nonisolated static func proposal(_ text: String?, current: String) -> String? {
        let name = (text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return name.isEmpty || name == current ? nil : name
    }

    /// What to tell the user when the core refused the name.
    nonisolated static func failure(_ error: Error) -> String {
        if case let CoreError.InvalidArgument(reason) = error { return "Couldn\u{2019}t rename: \(reason)" }
        return "Couldn\u{2019}t rename the Agent."
    }

    static func prompt(chatId: String, name: String, from controller: UIViewController, app: AppModel) {
        let alert = UIAlertController(title: "Rename Agent", message: nil, preferredStyle: .alert)
        alert.addTextField {
            $0.text = name
            $0.autocapitalizationType = .words
            $0.clearButtonMode = .whileEditing
            $0.accessibilityIdentifier = "agent-rename-field"
        }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Rename", style: .default) { [weak controller, weak app] _ in
            guard let app, let renamed = proposal(alert.textFields?.first?.text, current: name) else { return }
            do {
                try app.renameAgent(chatId: chatId, name: renamed)
            } catch {
                Toast.show(failure(error), in: controller?.view.window)
            }
        })
        var top = controller
        while let next = top.presentedViewController, !next.isBeingDismissed { top = next }
        top.present(alert, animated: true)
    }
}

/// The coordinator chat's Agent button, the last of the chat's actions.
@MainActor
enum AgentEntry {
    private static var itemKey: UInt8 = 0

    /// The Agent button, or nil when the chat isn't an Agent's coordinator.
    /// The session installs it with its other actions: an item put straight
    /// on `rightBarButtonItems` replaces them, and they replace it in turn.
    static func barItem(_ controller: UIViewController) -> UIBarButtonItem? {
        objc_getAssociatedObject(controller, &itemKey) as? UIBarButtonItem
    }

    static func attach(_ controller: UIViewController, chatId: String, app: AppModel) {
        guard let agent = app.client?.agentForChat(chatId: chatId) else { return }
        let agentId = agent.id
        let item = UIBarButtonItem(image: UIImage(systemName: "rectangle.3.group"), primaryAction: UIAction { [weak controller, weak app] _ in
            guard let controller, let app else { return }
            AgentScreen.present(agentId: agentId, segment: .board, from: controller, app: app)
        })
        item.accessibilityLabel = "Agent"
        item.accessibilityIdentifier = "session-agent"
        objc_setAssociatedObject(controller, &itemKey, item, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        (controller as? SessionViewController)?.installSessionNavItemsFromChrome()
    }
}
