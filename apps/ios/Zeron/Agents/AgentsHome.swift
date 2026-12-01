// The Agents group heading the Sessions page, like the desktop sidebar's
// Agents section: one row per non-archived Agent in the registry
// (`WorkspaceSnapshot.agents`, status derived in the core). A row opens the
// Agent's coordinator chat; its context menu also opens the Agent screen.
// Coordinator chats are left out of every session list by the core.

import UIKit

/// What an Agent row shows.
struct AgentRowVM: Hashable {
    let id: String
    var name: String
    var look: AgentLook
    var chatId: String
    /// The engine its coordinator runs on: where its sleep lives.
    var deviceId: String
    var deviceName: String?
    var status: AgentStatusKind
    var statusLabel: String
    /// Moon beside the subline when `statusLabel` is a sleep countdown.
    var sleeping: Bool
    var timeLabel: String
    var unseen: Bool

    init(_ a: AgentRowView) {
        id = a.id
        name = a.name
        look = AgentLook(a)
        chatId = a.chatId
        deviceId = a.deviceId
        deviceName = a.deviceName
        status = a.status
        statusLabel = a.statusLabel
        sleeping = false
        timeLabel = a.timeLabel
        unseen = a.unseen
    }
}

@MainActor
enum AgentsHome {
    static let sectionId = "agents"

    static func section(_ app: AppModel) -> (id: String, header: String, rows: [AgentRowVM])? {
        guard !app.agents.isEmpty else { return nil }
        // An Agent sleeps when its coordinator chat does. Sleeps are on each
        // Agent's host, not in the registry: the list follows those hosts
        // (`SessionListController.reload`) and the directory has their lists.
        let sleeps = app.sleeps
        let nowMs = AgentSleep.nowMs()
        let rows = app.agents.map { row -> AgentRowVM in
            var row = row
            if let sleep = AgentSleep.rowLine(status: row.status, sleepLabel: sleeps.rowLabel(chatId: row.chatId, nowMs: nowMs)) {
                row.statusLabel = sleep
                row.sleeping = true
            }
            return row
        }
        return (sectionId, "Agents", rows)
    }

    /// Long-press actions for an Agent row.
    static func menu(_ agent: AgentRowVM, from controller: UIViewController, app: AppModel) -> UIMenu {
        var items: [UIMenuElement] = [
            UIAction(title: "Open Chat", image: UIImage(systemName: "bubble.left")) { _ in
                AgentScreen.openChat(agent.chatId, from: controller)
            },
        ]
        // Asleep: bring its wake forward, as its chat's banner does.
        if let wake = app.sleeps.wakeNowAction(chatId: agent.chatId) { items.append(wake) }
        if let row = app.client?.agentForChat(chatId: agent.chatId) {
            let agentId = row.id
            let deviceId = row.deviceId
            items.append(UIAction(title: "Refresh", image: UIImage(systemName: "arrow.clockwise")) { [weak controller] _ in
                guard let controller else { return }
                AgentRefresh.start(agentId: agentId, deviceId: deviceId, from: controller, app: app)
            })
        }
        // Where a session row has it, and the same alert.
        items.append(UIAction(title: "Rename…", image: UIImage(systemName: "pencil")) { [weak controller] _ in
            guard let controller else { return }
            AgentRename.prompt(chatId: agent.chatId, name: agent.name, from: controller, app: app)
        })
        items.append(contentsOf: [
            UIAction(title: "Board", image: UIImage(systemName: "rectangle.3.group")) { _ in
                AgentScreen.present(agentId: agent.id, segment: .board, from: controller, app: app)
            },
            UIAction(title: "Settings", image: UIImage(systemName: "slider.horizontal.3")) { _ in
                AgentScreen.present(agentId: agent.id, segment: .settings, from: controller, app: app)
            },
        ])
        return UIMenu(children: items)
    }
}

/// Two-line Agent row: tile, name, and its status under it.
///
///   [R]  Release train ··························· 20m
///        ● Needs you · MacBook Pro
final class AgentCell: UICollectionViewListCell {
    static var height: CGFloat { (62 * TypeScale.factor).rounded() }

    private let tile = AgentTileView()
    private let title = FadingLabel()
    private let status = StatusGlyph()
    private let pause = UIImageView(image: UIImage(systemName: "pause.fill", withConfiguration: UIImage.SymbolConfiguration(pointSize: 9, weight: .semibold)))
    private let line = FadingLabel()
    private let time = UILabel()
    private var vm: AgentRowVM?

    override init(frame: CGRect) {
        super.init(frame: frame)
        title.textColor = Palette.text
        time.textAlignment = .right
        time.textColor = StatusTone.time
        pause.tintColor = Palette.tertiary
        pause.contentMode = .center
        for v in [tile, title, status, pause, line, time] as [UIView] { contentView.addSubview(v) }
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (cell: AgentCell, _) in
            if let vm = cell.vm { cell.configure(vm) }
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override func updateConfiguration(using state: UICellConfigurationState) {
        var bg = UIBackgroundConfiguration.listCell().updated(for: state)
        bg.backgroundColor = state.isHighlighted || state.isSelected ? Palette.controlFill : .clear
        bg.cornerRadius = 16
        bg.backgroundInsets = NSDirectionalEdgeInsets(top: 1, leading: 8, bottom: 1, trailing: 8)
        backgroundConfiguration = bg
    }

    override func preferredLayoutAttributesFitting(_ attrs: UICollectionViewLayoutAttributes) -> UICollectionViewLayoutAttributes {
        attrs.size.height = Self.height
        return attrs
    }

    static func glyph(_ status: AgentStatusKind) -> StatusGlyph.Kind {
        switch status {
        case .needsYou: .dot(StatusTone.input)
        case .working: .spinner
        case .errored: .dot(StatusTone.failed)
        case .unread: .check(StatusTone.done)
        case .paused, .idle: .none
        }
    }

    func configure(_ vm: AgentRowVM) {
        self.vm = vm
        tile.configure(vm.look)
        title.text = vm.name
        let attention = vm.unseen || vm.status == .needsYou
        title.font = Fonts.ui(attention ? .sansSemibold : .sansMedium, TypeScale.size(16.5))
        status.kind = vm.sleeping ? .none : Self.glyph(vm.status)
        status.isHidden = status.kind == .none
        pause.image = UIImage(systemName: vm.sleeping ? "moon" : "pause.fill", withConfiguration: UIImage.SymbolConfiguration(pointSize: 9, weight: .semibold))
        pause.isHidden = !vm.sleeping && vm.status != .paused
        let font = Fonts.ui(.sans, TypeScale.size(13.5))
        let tone: UIColor = switch vm.status {
        case .needsYou: Palette.accent
        case .errored: Palette.danger
        case .working: Palette.secondary
        case .unread: vm.sleeping ? Palette.secondary : StatusTone.done
        case .paused, .idle: vm.sleeping ? Palette.secondary : Palette.tertiary
        }
        let text = NSMutableAttributedString(string: vm.statusLabel, attributes: [.font: Fonts.ui(.sansMedium, TypeScale.size(13.5)), .foregroundColor: tone])
        if let device = vm.deviceName, !device.isEmpty {
            text.append(NSAttributedString(string: " · \(device)", attributes: [.font: font, .foregroundColor: Palette.secondary]))
        }
        line.attributedText = text
        time.text = vm.timeLabel
        time.font = Fonts.ui(.sansMedium, TypeScale.size(13))
        accessibilityLabel = [vm.name, vm.statusLabel, vm.deviceName].compactMap { $0 }.joined(separator: ", ")
        accessibilityIdentifier = "agent-\(vm.id)"
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let b = contentView.bounds
        let k = TypeScale.factor
        let left: CGFloat = 20, right: CGFloat = 20
        let side = (26 * k).rounded()
        tile.frame = CGRect(x: left, y: (b.height - side) / 2, width: side, height: side)
        let x = tile.frame.maxX + 14
        let titleH = (22 * k).rounded(), lineH = (18 * k).rounded()
        let titleY = (10 * k).rounded(), lineY = (35 * k).rounded()
        let tw = ceil(time.sizeThatFits(CGSize(width: 140, height: 40)).width)
        time.frame = CGRect(x: b.width - right - tw, y: titleY, width: tw, height: titleH)
        let trailing = tw > 0 ? time.frame.minX - 10 : b.width - right
        title.frame = CGRect(x: x, y: titleY, width: max(0, trailing - x), height: titleH)
        var lineX = x
        if !status.isHidden {
            status.frame = CGRect(x: x, y: lineY + lineH / 2 - 6, width: 12, height: 12)
            lineX = status.frame.maxX + 6
        } else if !pause.isHidden {
            pause.frame = CGRect(x: x, y: lineY + lineH / 2 - 6, width: 12, height: 12)
            lineX = pause.frame.maxX + 6
        }
        line.frame = CGRect(x: lineX, y: lineY, width: max(0, b.width - right - lineX), height: lineH)
    }
}
