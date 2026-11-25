// The pill row's persistent first pill: how well this chat is connected.
// A green dot alone while everything is live; a gray dot and words while it
// is reconnecting or weak; a red dot and words when the phone or the chat's
// computer is offline. Tapping it lists each link and offers a reconnect.

import UIKit

struct ConnectionStatus: Equatable {
    enum Tone: Equatable {
        case connected
        case weak
        case down
    }

    /// One link and how it's doing, for the pill's menu.
    struct Detail: Equatable {
        var name: String
        var state: String
    }

    var tone: Tone
    /// Shown beside the dot; nil while connected.
    var text: String?
    var details: [Detail]
    /// Why the sync service is down, when it says.
    var failure: String?
    /// The chat's own connection can be redialed.
    var canReconnect: Bool

    /// First match wins: the phone's own network, then the sync service, then
    /// the chat's computer, then the chat's room. `nil` hides the pill (the
    /// demo, which has no connections to report).
    static func of(connectivity: Connectivity?, room: RoomState?, host: HostInfo?, deliveryDegraded: Bool, isCloud: Bool) -> ConnectionStatus? {
        guard let connectivity, connectivity.state != .disabled else { return nil }
        let hostName = host?.name ?? (isCloud ? "Cloud machine" : "Host")
        let sync: String = switch connectivity.state {
        case .offline: "Phone offline"
        case .reconnecting: "Reconnecting"
        case .connected, .disabled: "Connected"
        }
        var details = [Detail(name: "Sync", state: sync)]
        if let host {
            details.append(Detail(name: hostName, state: host.online ? "Online" : isCloud ? "Asleep" : "Offline"))
        }
        if let room {
            details.append(Detail(name: "This chat", state: room.connected ? (room.degraded ? "Weak connection" : "Live") : "Reconnecting"))
        }
        let failure = connectivity.state == .connected ? nil : connectivity.lastFailure
        let roomDown = room.map { !$0.connected } ?? false
        func status(_ tone: Tone, _ text: String?) -> ConnectionStatus {
            ConnectionStatus(tone: tone, text: text, details: details, failure: failure,
                             canReconnect: tone != .connected && connectivity.state != .offline)
        }
        switch connectivity.state {
        case .offline:
            return status(.down, "Offline")
        case .reconnecting:
            return status(.weak, "Reconnecting…")
        case .connected, .disabled:
            break
        }
        if let host, !host.online {
            // A Cloud machine sleeps when idle and wakes on the next send.
            return isCloud ? status(.weak, "Machine asleep") : status(.down, "\(hostName) offline")
        }
        if roomDown {
            return status(.weak, "Reconnecting…")
        }
        if room?.degraded == true || deliveryDegraded {
            return status(.weak, "Weak connection")
        }
        return status(.connected, nil)
    }

    var dotColor: UIColor {
        switch tone {
        case .connected: Palette.success
        case .weak: Palette.tertiary
        case .down: Palette.danger
        }
    }

    var accessibilityLabel: String {
        text.map { "Connection: \($0)" } ?? "Connected"
    }
}

/// The dot (and words, when not connected) on a glass capsule.
final class ConnectionPill: UIButton {
    var onReconnect: (() -> Void)?
    private(set) var status: ConnectionStatus?

    init() {
        super.init(frame: .zero)
        showsMenuAsPrimaryAction = true
        accessibilityIdentifier = "pill-connection"
        setContentCompressionResistancePriority(.required, for: .horizontal)
        // The row's pill height; alone, the dot sits in a circle of it.
        NSLayoutConstraint.activate([
            heightAnchor.constraint(equalToConstant: 26),
            widthAnchor.constraint(greaterThanOrEqualToConstant: 26),
        ])
        // The tinted dot resolved its color for the old appearance.
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (pill: ConnectionPill, _: UITraitCollection) in
            guard let status = pill.status else { return }
            pill.status = nil
            pill.set(status)
        }
    }


    required init?(coder: NSCoder) { fatalError() }

    func set(_ next: ConnectionStatus) {
        guard next != status else { return }
        status = next
        var config = UIButton.Configuration.glass()
        config.cornerStyle = .capsule
        // Tinted on the image: the glass style overrides a color transformer here.
        config.image = UIImage(systemName: "circle.fill", withConfiguration: UIImage.SymbolConfiguration(pointSize: 8))?
            .withTintColor(next.dotColor, renderingMode: .alwaysOriginal)
        config.imagePadding = next.text == nil ? 0 : 6
        if let text = next.text {
            config.attributedTitle = AttributedString(text, attributes: AttributeContainer([
                .font: Fonts.ui(.sansMedium, 12),
                .foregroundColor: next.tone == .down ? Palette.text : Palette.secondary,
            ]))
            config.contentInsets = NSDirectionalEdgeInsets(top: 0, leading: 10, bottom: 0, trailing: 12)
        } else {
            config.attributedTitle = nil
            config.contentInsets = .zero
        }
        configuration = config
        accessibilityLabel = next.accessibilityLabel
        // Each link as a row (title, state underneath); tapping one just closes.
        let links: [UIMenuElement] = next.details.map { UIAction(title: $0.name, subtitle: $0.state) { _ in } }
        var actions: [UIMenuElement] = []
        if next.canReconnect {
            actions.append(UIAction(title: "Reconnect Now", image: UIImage(systemName: "arrow.clockwise")) { [weak self] _ in
                UISelectionFeedbackGenerator().selectionChanged()
                self?.onReconnect?()
            })
        }
        menu = UIMenu(title: next.failure ?? "", children: [
            UIMenu(options: .displayInline, children: links),
            UIMenu(options: .displayInline, children: actions),
        ])
    }
}
