// The Agent screen (docs/plans/2026-10-24-agents.md §4.10, the phone's
// half of the desktop's Agent pane): Board, Memory and Settings for one
// Agent. The registry row (settings, status) comes from the core's
// workspace snapshot; the ledger and memory come from the Agent's host while
// the screen shows (`AgentDetailFollow`). Directives and settings go to the
// host through the core. A decision the Agent needs is answered in its chat.

import UIKit

final class AgentViewController: UIViewController, UITableViewDataSource, UITableViewDelegate {
    enum Segment: Int, CaseIterable {
        case board, memory, settings

        init?(name: String) {
            switch name {
            case "board": self = .board
            case "memory": self = .memory
            case "settings": self = .settings
            default: return nil
            }
        }

        var title: String {
            switch self {
            case .board: "Board"
            case .memory: "Memory"
            case .settings: "Settings"
            }
        }
    }

    private let app: AppModel
    let agentId: String
    private var segment: Segment
    private var agent: AgentRowView?
    private var detail: AgentDetailView?
    private var problem: String?
    private let picker = UISegmentedControl()
    private let table = UITableView(frame: .zero, style: .insetGrouped)
    private let empty = UILabel()
    private var follow: AgentDetailFollow?
    private var token: AnyObject?

    init(app: AppModel, agentId: String, segment: Segment) {
        self.app = app
        self.agentId = agentId
        self.segment = segment
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    var shownSegment: Segment { segment }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.largeTitleDisplayMode = .never
        if navigationController?.viewControllers.first === self {
            navigationItem.rightBarButtonItem = UIBarButtonItem(systemItem: .close, primaryAction: UIAction { [weak self] _ in
                self?.dismiss(animated: true)
            })
        }
        let chat = UIBarButtonItem(image: UIImage(systemName: "bubble.left"), primaryAction: UIAction { [weak self] _ in
            guard let self, let chatId = self.agent?.chatId else { return }
            AgentScreen.openChat(chatId, from: self)
        })
        chat.accessibilityLabel = "Open Chat"
        chat.accessibilityIdentifier = "agent-open-chat"
        navigationItem.leftBarButtonItem = chat

        for s in Segment.allCases {
            picker.insertSegment(withTitle: s.title, at: s.rawValue, animated: false)
        }
        picker.selectedSegmentIndex = segment.rawValue
        picker.accessibilityIdentifier = "agent-segments"
        picker.addAction(UIAction { [weak self] _ in
            guard let self, let s = Segment(rawValue: self.picker.selectedSegmentIndex) else { return }
            self.segment = s
            self.reload()
        }, for: .valueChanged)
        picker.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(picker)

        table.translatesAutoresizingMaskIntoConstraints = false
        table.backgroundColor = .clear
        table.dataSource = self
        table.delegate = self
        table.accessibilityIdentifier = "agent-table"
        table.register(UITableViewCell.self, forCellReuseIdentifier: "cell")
        view.addSubview(table)
        empty.font = Fonts.ui(.sans, 15)
        empty.textColor = Palette.tertiary
        empty.textAlignment = .center
        empty.numberOfLines = 0
        empty.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(empty)
        NSLayoutConstraint.activate([
            picker.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 8),
            picker.leadingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 16),
            picker.trailingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -16),
            table.topAnchor.constraint(equalTo: picker.bottomAnchor, constant: 4),
            table.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            table.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            table.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            empty.centerYAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerYAnchor),
            empty.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 32),
            empty.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -32),
        ])

        token = app.observe { [weak self] in self?.agentChanged() }
        agentChanged()
        let follow = AgentDetailFollow(agentId: agentId, app: app, onDetail: { [weak self] detail in
            self?.problem = nil
            self?.detail = detail
            self?.reload()
        }, onProblem: { [weak self] problem in
            self?.problem = problem
            self?.reload()
        })
        self.follow = follow
        follow.start()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        if navigationController?.isBeingDismissed == true || navigationController?.presentingViewController == nil {
            follow?.stop()
        }
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        follow?.start()
    }

    private func agentChanged() {
        agent = app.agentRows.first { $0.id == agentId }
        title = agent?.name ?? "Agent"
        reload()
    }

    private func reload() {
        empty.text = emptyText
        empty.isHidden = emptyText == nil
        table.reloadData()
    }

    /// Why a segment shows nothing, if it does.
    private var emptyText: String? {
        if agent == nil { return "This Agent is gone. It may have been archived." }
        if segment == .settings { return nil }
        guard let detail else {
            if let problem { return "Can't reach \(agent?.deviceName ?? "the Agent's host"): \(problem)" }
            return "Loading…"
        }
        switch segment {
        case .board: return detail.board.isEmpty ? "No tasks yet. Give the Agent a directive from its chat." : nil
        case .memory: return detail.memoryFiles.isEmpty ? "No memory files yet." : nil
        case .settings: return nil
        }
    }

    // MARK: Rows

    private enum Row {
        case task(AgentTaskView)
        case memory(String)
        case name
        case look
        case autonomy
        case width
        case attempts
        case pause
        case archive
        case directive
        case info(String, String)
    }

    private struct Section {
        var header: String?
        var footer: String?
        var rows: [Row]
    }

    private var sections: [Section] {
        if emptyText != nil { return [] }
        switch segment {
        case .board:
            return (detail?.board ?? []).map { group in
                Section(header: "\(group.label) · \(group.tasks.count)", rows: group.tasks.map(Row.task))
            }
        case .memory:
            return [Section(header: "In the Agent's home folder", rows: (detail?.memoryFiles ?? []).map(Row.memory))]
        case .settings:
            guard let agent else { return [] }
            var details: [Row] = [.info("Host", agent.deviceName ?? agent.deviceId)]
            if !agent.projectNames.isEmpty { details.append(.info("Projects", agent.projectNames.joined(separator: ", "))) }
            if let model = agent.modelLabel { details.append(.info("Coordinator", model)) }
            if let home = agent.home { details.append(.info("Home", home)) }
            return [
                Section(header: nil, rows: [.name, .look]),
                Section(header: "Behaviour", footer: autonomyFooter(agent.autonomy), rows: [.autonomy, .width, .attempts]),
                Section(header: nil, rows: [.directive]),
                Section(header: "Details", rows: details),
                Section(header: nil, footer: "Archiving archives its chat too. Memory and the task ledger stay on the host.", rows: [.pause, .archive]),
            ]
        }
    }

    private func autonomyFooter(_ autonomy: AgentAutonomy) -> String {
        switch autonomy {
        case .cautious: "Asks before starting each task and before any outward action."
        case .pragmatic: "Starts and steers its own workers; asks before merging or posting."
        case .autonomous: "Also marks PRs ready and posts updates; still asks to merge."
        }
    }

    private func row(_ path: IndexPath) -> Row { sections[path.section].rows[path.row] }

    func numberOfSections(in tableView: UITableView) -> Int { sections.count }

    func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int { sections[section].rows.count }

    func tableView(_ tableView: UITableView, titleForHeaderInSection section: Int) -> String? { sections[section].header }

    func tableView(_ tableView: UITableView, titleForFooterInSection section: Int) -> String? { sections[section].footer }

    func tableView(_ tableView: UITableView, willDisplayHeaderView view: UIView, forSection section: Int) {
        AgentTableStyle.header(view)
    }

    func tableView(_ tableView: UITableView, willDisplayFooterView view: UIView, forSection section: Int) {
        AgentTableStyle.footer(view)
    }

    func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let cell = tableView.dequeueReusableCell(withIdentifier: "cell", for: indexPath)
        cell.accessoryType = .none
        cell.accessoryView = nil
        cell.selectionStyle = .default
        cell.accessibilityIdentifier = nil
        cell.backgroundColor = Palette.elevated
        var c = UIListContentConfiguration.subtitleCell()
        c.textProperties.font = Fonts.ui(.sansMedium, 16)
        c.textProperties.color = Palette.text
        c.secondaryTextProperties.font = Fonts.ui(.sans, 13.5)
        c.secondaryTextProperties.color = Palette.secondary
        c.textToSecondaryTextVerticalPadding = 3
        switch row(indexPath) {
        case let .task(t):
            let text = NSMutableAttributedString(string: t.id + "  ", attributes: [.font: Fonts.ui(.monoMedium, 13), .foregroundColor: Palette.tertiary])
            text.append(NSAttributedString(string: t.title, attributes: [.font: Fonts.ui(.sansMedium, 16), .foregroundColor: Palette.text]))
            c.attributedText = text
            c.secondaryAttributedText = taskLine(t)
            let (symbol, tint) = taskSymbol(t)
            c.image = UIImage(systemName: symbol)
            c.imageProperties.tintColor = tint
            if t.workerChatId != nil { cell.accessoryType = .disclosureIndicator } else { cell.selectionStyle = .none }
            cell.accessibilityIdentifier = "agent-task-\(t.id)"
        case let .memory(path):
            c = Self.styled(.cell())
            c.text = path
            c.textProperties.font = Fonts.ui(.mono, 15)
            c.image = UIImage(systemName: "doc.text")
            c.imageProperties.tintColor = Palette.secondary
            cell.accessoryType = .disclosureIndicator
            cell.accessibilityIdentifier = "agent-memory-\(path)"
        case .name:
            c = Self.styled(.valueCell())
            c.text = "Name"
            c.secondaryText = agent?.name
            cell.accessoryType = .disclosureIndicator
            cell.accessibilityIdentifier = "agent-name"
        case .look:
            c = Self.styled(.cell())
            c.text = "Icon and colour"
            if let agent {
                let tile = AgentTileView(frame: CGRect(x: 0, y: 0, width: 30, height: 30))
                tile.configure(AgentLook(agent))
                cell.accessoryView = tile
            }
            cell.accessibilityIdentifier = "agent-look"
        case .autonomy:
            c = Self.styled(.valueCell())
            c.text = "Autonomy"
            c.secondaryText = agent.map { agentAutonomyLabel(autonomy: $0.autonomy) }
            cell.accessoryType = .disclosureIndicator
            cell.accessibilityIdentifier = "agent-autonomy"
        case .width:
            c = Self.styled(.valueCell())
            c.text = "Workers at once"
            c.secondaryText = agent.map { "\($0.width)" }
            cell.accessoryView = stepper(value: agent?.width ?? 4, max: 16) { [weak self] v in self?.update(AgentSettingsPatch(width: v)) }
            cell.selectionStyle = .none
        case .attempts:
            c = Self.styled(.valueCell())
            c.text = "Attempts per task"
            c.secondaryText = agent.map { "\($0.attemptsPerTask)" }
            cell.accessoryView = stepper(value: agent?.attemptsPerTask ?? 3, max: 10) { [weak self] v in self?.update(AgentSettingsPatch(attemptsPerTask: v)) }
            cell.selectionStyle = .none
        case .pause:
            c = Self.styled(.cell())
            let paused = agent?.state == .paused
            c.text = paused ? "Resume" : "Pause"
            c.image = UIImage(systemName: paused ? "play.fill" : "pause.fill")
            c.imageProperties.tintColor = Palette.accent
            c.textProperties.color = Palette.accent
            cell.accessibilityIdentifier = "agent-pause"
        case .archive:
            c = Self.styled(.cell())
            c.text = "Archive Agent…"
            c.image = UIImage(systemName: "archivebox")
            c.imageProperties.tintColor = Palette.danger
            c.textProperties.color = Palette.danger
            cell.accessibilityIdentifier = "agent-archive"
        case .directive:
            c = Self.styled(.cell())
            c.text = "Send a Directive…"
            c.image = UIImage(systemName: "text.badge.plus")
            c.imageProperties.tintColor = Palette.accent
            c.textProperties.color = Palette.accent
            cell.accessibilityIdentifier = "agent-directive"
        case let .info(label, value):
            c = Self.styled(.valueCell())
            c.text = label
            c.secondaryText = value
            c.secondaryTextProperties.numberOfLines = 2
            cell.selectionStyle = .none
        }
        cell.contentConfiguration = c
        return cell
    }

    /// The app's type on a stock list cell.
    private static func styled(_ base: UIListContentConfiguration) -> UIListContentConfiguration {
        var c = base
        c.textProperties.font = Fonts.ui(.sansMedium, 16)
        c.textProperties.color = Palette.text
        c.secondaryTextProperties.font = Fonts.ui(.sans, 15)
        c.secondaryTextProperties.color = Palette.secondary
        return c
    }

    private func taskLine(_ t: AgentTaskView) -> NSAttributedString {
        let font = Fonts.ui(.sans, 13.5)
        let out = NSMutableAttributedString()
        func add(_ text: String, _ color: UIColor) {
            if out.length > 0 { out.append(NSAttributedString(string: " · ", attributes: [.font: font, .foregroundColor: Palette.tertiary])) }
            out.append(NSAttributedString(string: text, attributes: [.font: font, .foregroundColor: color]))
        }
        if let attempt = t.attemptLabel { add(attempt, Palette.secondary) }
        if let check = t.checkLabel { add(check, t.checkPassed == true ? Palette.success : Palette.danger) }
        if let chatId = t.workerChatId {
            // The live row, when this device has it, over the frame's.
            let worker = app.row(chatId)
            let working = (worker?.indicator ?? t.workerIndicator) == .working
            if t.workerLive {
                add(working ? "Worker working" : "Worker idle", working ? StatusTone.working : Palette.secondary)
            } else {
                add("Last worker", Palette.tertiary)
            }
        }
        if out.length == 0 { add(t.statusLabel, Palette.tertiary) }
        if !t.notes.isEmpty {
            out.append(NSAttributedString(string: "\n" + t.notes, attributes: [.font: font, .foregroundColor: Palette.tertiary]))
        }
        return out
    }

    private func taskSymbol(_ t: AgentTaskView) -> (String, UIColor) {
        switch t.statusLabel {
        case "Running": return ("play.circle.fill", StatusTone.working)
        case "Verifying", "Review": return t.checkPassed == false ? ("xmark.circle.fill", Palette.danger) : ("checkmark.circle", Palette.success)
        case "Blocked": return ("exclamationmark.octagon.fill", Palette.warning)
        case "Done": return ("checkmark.circle.fill", Palette.success)
        case "Cancelled": return ("minus.circle", Palette.tertiary)
        default: return ("circle", Palette.tertiary)
        }
    }

    private func stepper(value: UInt32, max: Double, changed: @escaping (UInt32) -> Void) -> UIStepper {
        let stepper = UIStepper()
        stepper.minimumValue = 1
        stepper.maximumValue = max
        stepper.value = Double(value)
        stepper.addAction(UIAction { action in
            guard let s = action.sender as? UIStepper else { return }
            changed(UInt32(s.value))
        }, for: .valueChanged)
        return stepper
    }

    func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        tableView.deselectRow(at: indexPath, animated: true)
        switch row(indexPath) {
        case let .task(t):
            if let chatId = t.workerChatId { AgentScreen.openChat(chatId, from: self) }
        case let .memory(path):
            navigationController?.pushViewController(AgentMemoryViewController(app: app, agentId: agentId, path: path), animated: true)
        case .name:
            if let agent { AgentRename.prompt(chatId: agent.chatId, name: agent.name, from: self, app: app) }
        case .look:
            pickLook()
        case .autonomy:
            chooseAutonomy(from: tableView.cellForRow(at: indexPath))
        case .pause:
            update(AgentSettingsPatch(state: agent?.state == .paused ? .active : .paused))
        case .archive:
            confirmArchive(from: tableView.cellForRow(at: indexPath))
        case .directive:
            promptForDirective()
        default:
            break
        }
    }

    // MARK: Actions

    private func promptForDirective() {
        guard let name = agent?.name else { return }
        let alert = UIAlertController(title: "New Directive", message: "\(name) records it and starts on it.", preferredStyle: .alert)
        alert.addTextField { $0.placeholder = "What should it work on?"; $0.autocapitalizationType = .sentences }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Send", style: .default) { [weak self] _ in
            let text = alert.textFields?.first?.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            guard !text.isEmpty, let self, let client = self.app.client else { return }
            let agentId = self.agentId
            Task { @MainActor [weak self] in
                do {
                    try await client.agentDirective(agentId: agentId, text: text)
                    self?.toast("Directive sent")
                } catch {
                    self?.toast("Couldn't send it: \(HostRelay.relayError(error, method: "AgentDirective").localizedDescription)")
                }
            }
        })
        present(alert, animated: true)
    }

    private func chooseAutonomy(from cell: UITableViewCell?) {
        let sheet = UIAlertController(title: "Autonomy", message: "How much the Agent does without asking.", preferredStyle: .actionSheet)
        for option in [AgentAutonomy.cautious, .pragmatic, .autonomous] {
            let label = agentAutonomyLabel(autonomy: option) + (agent?.autonomy == option ? " ✓" : "")
            sheet.addAction(UIAlertAction(title: label, style: .default) { [weak self] _ in
                self?.update(AgentSettingsPatch(autonomy: option))
            })
        }
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        sheet.popoverPresentationController?.sourceView = cell ?? view
        present(sheet, animated: true)
    }

    private func confirmArchive(from cell: UITableViewCell?) {
        guard let agent else { return }
        let alert = UIAlertController(title: "Archive “\(agent.name)”?", message: "It stops working and leaves the Agents list; its chat is archived too. Memory and the task ledger stay on \(agent.deviceName ?? "its host").", preferredStyle: .actionSheet)
        alert.addAction(UIAlertAction(title: "Archive Agent", style: .destructive) { [weak self] _ in
            self?.update(AgentSettingsPatch(state: .archived)) { [weak self] in self?.dismiss(animated: true) }
        })
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.popoverPresentationController?.sourceView = cell ?? view
        present(alert, animated: true)
    }

    private func pickLook() {
        guard let agent else { return }
        let picker = AgentLookViewController(icon: agent.icon, tint: agent.tint, name: agent.name) { [weak self] pick in
            switch pick {
            case let .icon(name): self?.update(AgentSettingsPatch(icon: name ?? ""))
            case let .tint(key): self?.update(AgentSettingsPatch(tint: key ?? ""))
            }
        }
        navigationController?.pushViewController(picker, animated: true)
    }

    private func update(_ patch: AgentSettingsPatch, then: (() -> Void)? = nil) {
        guard let client = app.client else { return }
        let agentId = agentId
        Task { @MainActor [weak self] in
            do {
                try await client.updateAgent(agentId: agentId, patch: patch)
                then?()
            } catch {
                self?.toast("Couldn't change it: \(HostRelay.relayError(error, method: "UpdateAgent").localizedDescription)")
                self?.reload()
            }
        }
    }

    private func toast(_ text: String) {
        Toast.show(text, in: view.window)
    }
}

/// Section titles in the app's type (the Agent screens' grouped tables).
enum AgentTableStyle {
    static func header(_ view: UIView) {
        style(view, font: Fonts.ui(.sansSemibold, 13), color: Palette.secondary)
    }

    static func footer(_ view: UIView) {
        style(view, font: Fonts.ui(.sans, 13), color: Palette.tertiary)
    }

    private static func style(_ view: UIView, font: UIFont, color: UIColor) {
        guard let view = view as? UITableViewHeaderFooterView, var c = view.contentConfiguration as? UIListContentConfiguration else { return }
        c.textProperties.font = font
        c.textProperties.color = color
        view.contentConfiguration = c
    }
}
