import UIKit

/// What the session title shows for one chat. The bar, the ⋯ menu, and the
/// deck all read this so they can't disagree.
struct AgentSessionChrome: Equatable {
    var subtitle: String
    /// New chat. Off on an Agent's coordinator screen.
    var showsNewChat: Bool
    /// Set when the icon is the Agent's look. Nil keeps the project mark.
    var agentLook: AgentLook?
}

/// The Agent whose coordinator chat is open.
struct AgentCoordinatorChrome: Equatable {
    var deviceName: String?
    var look: AgentLook
}

/// Side chats and ordinary chats keep `subtitle`, the project mark, and New
/// chat. A coordinator's subtitle is its host device, or nothing when that
/// name is missing — never the project-less "No project" line.
func agentSessionChrome(isSideChat: Bool, subtitle: String, coordinator: AgentCoordinatorChrome?) -> AgentSessionChrome {
    guard let coordinator, !isSideChat else {
        return AgentSessionChrome(subtitle: subtitle, showsNewChat: true, agentLook: nil)
    }
    let device = coordinator.deviceName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    return AgentSessionChrome(subtitle: device, showsNewChat: false, agentLook: coordinator.look)
}
