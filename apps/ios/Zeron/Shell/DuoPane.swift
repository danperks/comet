import CoreGraphics
import Foundation

/// Which side column the wide (Duo / regular) shell is showing beside the chat.
/// Both closed is allowed. Both open is not: opening one closes the other.
enum DuoPane: Equatable {
    case none
    case sessions
    case chatPane
}

/// The wide shell's pane. Buttons and edge swipes share these transitions.
struct DuoPaneMachine: Equatable {
    var pane: DuoPane

    init(pane: DuoPane = .sessions) {
        self.pane = pane
    }

    mutating func openSessions() { pane = .sessions }
    mutating func closeSessions() { if pane == .sessions { pane = .none } }
    mutating func openChatPane() { pane = .chatPane }
    mutating func closeChatPane() { if pane == .chatPane { pane = .none } }

    mutating func toggleSessions() {
        if pane == .sessions { closeSessions() } else { openSessions() }
    }

    mutating func toggleChatPane() {
        if pane == .chatPane { closeChatPane() } else { openChatPane() }
    }
}

enum DuoPaneEdge {
    case leading
    case trailing
}

enum DuoPaneGesture {
    /// The pan belongs to the chat column only. A point on the sessions column, the inspector, or the Duo bar is outside `chatColumn`.
    static func accepts(point: CGPoint, chatColumn: CGRect) -> Bool {
        chatColumn.contains(point)
    }

    /// Left third opens sessions, right third opens the chat pane. The middle is the transcript. `x` and `width` are in the chat column, not the window.
    static func zone(x: CGFloat, width: CGFloat) -> DuoPaneEdge? {
        guard width > 0 else { return nil }
        if x < width / 3 { return .leading }
        if x > width * 2 / 3 { return .trailing }
        return nil
    }

    /// A drag the transcript should not treat as a scroll. Decided from velocity or translation.
    static func isClearlyHorizontal(dx: CGFloat, dy: CGFloat) -> Bool {
        abs(dx) > 1.8 * abs(dy)
    }

    /// Where an edge pan on the chat column should leave the shell.
    /// `horizontal` is the finger's x delta (positive moves right).
    /// A leading-edge drag that starts over an open sessions column closes it
    /// when the finger moves left. Returns nil when the drag is too small or
    /// the edge does not own that direction.
    static func resolve(machine: DuoPaneMachine, edge: DuoPaneEdge, horizontal: CGFloat, threshold: CGFloat = 48) -> DuoPane? {
        guard abs(horizontal) >= threshold else { return nil }
        var next = machine
        switch edge {
        case .leading:
            if horizontal > 0 {
                next.openSessions()
            } else if machine.pane == .sessions {
                next.closeSessions()
            } else {
                return nil
            }
        case .trailing:
            if horizontal < 0 {
                next.openChatPane()
            } else if machine.pane == .chatPane {
                next.closeChatPane()
            } else {
                return nil
            }
        }
        return next.pane == machine.pane ? nil : next.pane
    }
}
