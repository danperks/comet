// A decision an Agent's coordinator put to the user (`ask_human`) is a card
// in its transcript, laid out by the core (crates/mobile/src/layout/rows.rs):
// a button per option and "Other…" while the Agent's host says it is open.
// This reads what those buttons fire, and sends the answer to the host.

import UIKit

/// What an ask card's button fired: `<action>:<payload>` from the row.
enum AgentPromptAction: Equatable {
    /// An option: the prompt's id and the option's text.
    case answer(itemId: String, answer: String)
    /// "Other…": the user types the answer.
    case other(itemId: String)

    init?(_ fired: String) {
        if let itemId = Self.payload(fired, of: "agent-answer-other"), !itemId.isEmpty {
            self = .other(itemId: itemId)
        } else if let payload = Self.payload(fired, of: "agent-answer"),
                  let split = payload.firstIndex(of: "\n") {
            let itemId = String(payload[..<split])
            let answer = String(payload[payload.index(after: split)...])
            guard !itemId.isEmpty, !answer.isEmpty else { return nil }
            self = .answer(itemId: itemId, answer: answer)
        } else {
            return nil
        }
    }

    private static func payload(_ fired: String, of action: String) -> String? {
        fired.hasPrefix(action + ":") ? String(fired.dropFirst(action.count + 1)) : nil
    }
}

/// Answers the open prompt of the Agent a chat coordinates.
@MainActor
final class AgentPromptAnswers {
    private let chatId: String
    private weak var app: AppModel?
    /// Prompts with an answer on its way (a second tap waits for the card).
    private var sending = Set<String>()

    init(chatId: String, app: AppModel) {
        self.chatId = chatId
        self.app = app
    }

    /// True when `fired` was an ask card's button (handled here).
    func handle(_ fired: String, from controller: UIViewController) -> Bool {
        guard let action = AgentPromptAction(fired) else { return false }
        switch action {
        case let .answer(itemId, answer):
            send(itemId: itemId, answer: answer, from: controller)
        case let .other(itemId):
            let alert = UIAlertController(title: "Your Answer", message: nil, preferredStyle: .alert)
            alert.addTextField { $0.placeholder = "Something else"; $0.autocapitalizationType = .sentences }
            alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
            alert.addAction(UIAlertAction(title: "Send", style: .default) { [weak self, weak controller] _ in
                let text = alert.textFields?.first?.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                guard !text.isEmpty, let controller else { return }
                self?.send(itemId: itemId, answer: text, from: controller)
            })
            controller.present(alert, animated: true)
        }
        return true
    }

    private func send(itemId: String, answer: String, from controller: UIViewController) {
        guard !sending.contains(itemId), let client = app?.client,
              let agent = client.agentForChat(chatId: chatId) else { return }
        sending.insert(itemId)
        let agentId = agent.id
        Task { @MainActor [weak self, weak controller] in
            do {
                // The card closes when the host's inbox says so.
                try await client.answerAgent(agentId: agentId, itemId: itemId, answer: answer)
            } catch {
                Toast.show(
                    "Couldn't send the answer: \(HostRelay.relayError(error, method: "AgentAnswer").localizedDescription)",
                    in: controller?.view.window
                )
            }
            self?.sending.remove(itemId)
        }
    }
}
