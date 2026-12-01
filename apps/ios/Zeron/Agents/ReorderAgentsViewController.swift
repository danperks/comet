// Modal reorder sheet for Agents, opened from the "Agents" section header's
// context menu ("Reorder…"). Always in editing mode so native drag handles
// appear without delete controls; saving writes CRDT orderKeys that sync
// across iOS, desktop, and engine.

import UIKit

final class ReorderAgentsViewController: UITableViewController {
    private let initialIds: [String]
    private(set) var items: [AgentRowVM]
    private let onSave: ([String]) -> Void
    private var saveButton: UIBarButtonItem?

    var hasChanges: Bool {
        items.map(\.id) != initialIds
    }

    init(agents: [AgentRowVM], onSave: @escaping ([String]) -> Void) {
        self.initialIds = agents.map(\.id)
        self.items = agents
        self.onSave = onSave
        super.init(style: .insetGrouped)
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Present the reorder sheet over `controller`.
    @MainActor
    static func present(from controller: UIViewController, app: AppModel) {
        let vc = ReorderAgentsViewController(agents: app.agents) { ids in
            app.reorderAgents(ids)
        }
        let nav = UINavigationController(rootViewController: vc)
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.medium(), .large()]
            sheet.prefersGrabberVisible = true
        }
        controller.present(nav, animated: true)
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Reorder Agents"
        view.backgroundColor = Palette.background
        tableView.backgroundColor = Palette.background
        tableView.accessibilityIdentifier = "reorder-agents-sheet"
        tableView.register(Cell.self, forCellReuseIdentifier: Cell.reuseId)
        tableView.isEditing = true
        tableView.allowsSelectionDuringEditing = false
        tableView.rowHeight = UITableView.automaticDimension
        tableView.estimatedRowHeight = 56

        let cancel = UIBarButtonItem(barButtonSystemItem: .cancel, target: self, action: #selector(cancelTapped))
        cancel.accessibilityIdentifier = "reorder-agents-cancel"
        navigationItem.leftBarButtonItem = cancel

        let save = UIBarButtonItem(title: "Save", style: .done, target: self, action: #selector(saveTapped))
        save.accessibilityIdentifier = "reorder-agents-save"
        save.isEnabled = false
        navigationItem.rightBarButtonItem = save
        saveButton = save
    }

    @objc func cancelTapped() {
        dismiss(animated: true)
    }

    @objc func saveTapped() {
        guard hasChanges else { return }
        onSave(items.map(\.id))
        dismiss(animated: true)
    }

    private func updateSaveState() {
        saveButton?.isEnabled = hasChanges
    }

    /// Move an item programmatically (used by VoiceOver custom actions).
    @discardableResult
    func moveItem(from source: Int, to destination: Int) -> Bool {
        guard source != destination,
              items.indices.contains(source),
              items.indices.contains(destination)
        else { return false }
        let moved = items.remove(at: source)
        items.insert(moved, at: destination)
        if isViewLoaded {
            tableView.moveRow(at: IndexPath(row: source, section: 0), to: IndexPath(row: destination, section: 0))
            refreshAccessibilityActions()
        }
        updateSaveState()
        return true
    }

    private func accessibilityActions(for id: String) -> [UIAccessibilityCustomAction] {
        guard let index = items.firstIndex(where: { $0.id == id }) else { return [] }
        var actions: [UIAccessibilityCustomAction] = []
        if index > 0 {
            actions.append(UIAccessibilityCustomAction(name: "Move Up") { [weak self] _ in
                guard let self, let current = self.items.firstIndex(where: { $0.id == id }), current > 0 else { return false }
                return self.moveItem(from: current, to: current - 1)
            })
        }
        if index + 1 < items.count {
            actions.append(UIAccessibilityCustomAction(name: "Move Down") { [weak self] _ in
                guard let self, let current = self.items.firstIndex(where: { $0.id == id }), current + 1 < self.items.count else { return false }
                return self.moveItem(from: current, to: current + 1)
            })
        }
        return actions
    }

    private func refreshAccessibilityActions() {
        for path in tableView.indexPathsForVisibleRows ?? [] {
            guard items.indices.contains(path.row),
                  let cell = tableView.cellForRow(at: path)
            else { continue }
            cell.accessibilityCustomActions = accessibilityActions(for: items[path.row].id)
        }
    }

    // MARK: UITableViewDataSource / UITableViewDelegate

    override func numberOfSections(in tableView: UITableView) -> Int { 1 }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        items.count
    }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let cell = tableView.dequeueReusableCell(withIdentifier: Cell.reuseId, for: indexPath) as! Cell
        let agent = items[indexPath.row]
        cell.configure(agent)
        cell.accessibilityCustomActions = accessibilityActions(for: agent.id)
        return cell
    }

    override func tableView(_ tableView: UITableView, canMoveRowAt indexPath: IndexPath) -> Bool {
        true
    }

    override func tableView(_ tableView: UITableView, editingStyleForRowAt indexPath: IndexPath) -> UITableViewCell.EditingStyle {
        .none
    }

    override func tableView(_ tableView: UITableView, shouldIndentWhileEditingRowAt indexPath: IndexPath) -> Bool {
        false
    }

    override func tableView(_ tableView: UITableView, moveRowAt sourceIndexPath: IndexPath, to destinationIndexPath: IndexPath) {
        guard sourceIndexPath.row != destinationIndexPath.row,
              items.indices.contains(sourceIndexPath.row),
              items.indices.contains(destinationIndexPath.row)
        else { return }
        let moved = items.remove(at: sourceIndexPath.row)
        items.insert(moved, at: destinationIndexPath.row)
        updateSaveState()
        refreshAccessibilityActions()
    }

    // MARK: Cell

    private final class Cell: UITableViewCell {
        static let reuseId = "reorder-agent-cell"

        private let tile = AgentTileView()
        private let nameLabel = UILabel()
        private let deviceLabel = UILabel()
        private let stack = UIStackView()
        private var vm: AgentRowVM?

        override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
            super.init(style: style, reuseIdentifier: reuseIdentifier)
            selectionStyle = .none
            backgroundColor = Palette.elevated

            tile.translatesAutoresizingMaskIntoConstraints = false
            nameLabel.textColor = Palette.text
            nameLabel.lineBreakMode = .byTruncatingTail
            nameLabel.adjustsFontForContentSizeCategory = true
            deviceLabel.textColor = Palette.secondary
            deviceLabel.lineBreakMode = .byTruncatingTail
            deviceLabel.adjustsFontForContentSizeCategory = true

            stack.axis = .vertical
            stack.spacing = 2
            stack.alignment = .fill
            stack.translatesAutoresizingMaskIntoConstraints = false
            stack.addArrangedSubview(nameLabel)
            stack.addArrangedSubview(deviceLabel)

            contentView.addSubview(tile)
            contentView.addSubview(stack)

            let minHeight = contentView.heightAnchor.constraint(greaterThanOrEqualToConstant: 54)
            minHeight.priority = .defaultHigh

            NSLayoutConstraint.activate([
                tile.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 16),
                tile.centerYAnchor.constraint(equalTo: contentView.centerYAnchor),
                tile.widthAnchor.constraint(equalToConstant: 26),
                tile.heightAnchor.constraint(equalToConstant: 26),

                stack.leadingAnchor.constraint(equalTo: tile.trailingAnchor, constant: 12),
                stack.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -12),
                stack.topAnchor.constraint(greaterThanOrEqualTo: contentView.topAnchor, constant: 10),
                stack.bottomAnchor.constraint(lessThanOrEqualTo: contentView.bottomAnchor, constant: -10),
                stack.centerYAnchor.constraint(equalTo: contentView.centerYAnchor),
                minHeight,
            ])

            registerForTraitChanges([UITraitUserInterfaceStyle.self, UITraitPreferredContentSizeCategory.self]) { (cell: Cell, _) in
                if let vm = cell.vm { cell.configure(vm) }
            }
        }

        required init?(coder: NSCoder) { fatalError() }

        func configure(_ vm: AgentRowVM) {
            self.vm = vm
            backgroundColor = Palette.elevated
            tile.configure(vm.look)
            nameLabel.text = vm.name
            nameLabel.font = Fonts.ui(.sansMedium, TypeScale.size(16))
            nameLabel.textColor = Palette.text
            if let device = vm.deviceName, !device.isEmpty {
                deviceLabel.text = device
                deviceLabel.font = Fonts.ui(.sans, TypeScale.size(13))
                deviceLabel.textColor = Palette.secondary
                deviceLabel.isHidden = false
            } else {
                deviceLabel.text = nil
                deviceLabel.isHidden = true
            }
            accessibilityIdentifier = "reorder-agent-\(vm.id)"
            accessibilityLabel = [vm.name, vm.deviceName].compactMap { $0 }.joined(separator: ", ")
        }
    }
}
