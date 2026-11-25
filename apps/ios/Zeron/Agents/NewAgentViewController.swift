// The New Agent form (the desktop's New Agent sheet, simplified): name and
// look (icon and colour), a host and its projects (an Agent's projects all live on its host), the
// coordinator's harness and model as that host offers them, autonomy, and a
// first directive. `CreateAgent` goes to the host, which writes the row and
// starts the coordinator; the form then opens the coordinator chat.

import UIKit

final class NewAgentViewController: UITableViewController, UITextFieldDelegate, UITextViewDelegate {
    private enum Section: Int, CaseIterable {
        case name, host, projects, coordinator, autonomy, directive

        var header: String? {
            switch self {
            case .name: "Name"
            case .host: "Host"
            case .projects: "Projects"
            case .coordinator: "Coordinator"
            case .autonomy: "Autonomy"
            case .directive: "First directive"
            }
        }
    }

    private let app: AppModel
    private let nameField = UITextField()
    private let directiveView = UITextView()
    private var hosts: [DeviceView] = []
    private var hostId: String?
    private var picked: [String] = []
    private var harnesses: [HarnessInfo] = []
    private var harness: String?
    private var models: [ModelInfo] = []
    private var model: String?
    private var autonomy = AgentAutonomy.pragmatic
    private var icon: String?
    private var tint: String?
    private let lookTile = AgentTileView(frame: CGRect(x: 0, y: 0, width: 30, height: 30))
    private var creating = false

    init(app: AppModel) {
        self.app = app
        super.init(style: .insetGrouped)
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Present the form over `controller`.
    static func present(from controller: UIViewController, app: AppModel) {
        let nav = UINavigationController(rootViewController: NewAgentViewController(app: app))
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.large()]
            sheet.prefersGrabberVisible = true
        }
        controller.present(nav, animated: true)
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        title = "New Agent"
        view.backgroundColor = Palette.background
        tableView.register(UITableViewCell.self, forCellReuseIdentifier: "cell")
        navigationItem.leftBarButtonItem = UIBarButtonItem(systemItem: .cancel, primaryAction: UIAction { [weak self] _ in
            self?.dismiss(animated: true)
        })
        let create = UIBarButtonItem(title: "Create", primaryAction: UIAction { [weak self] _ in self?.create() })
        create.style = .prominent
        create.accessibilityIdentifier = "new-agent-create"
        navigationItem.rightBarButtonItem = create
        nameField.placeholder = "Release train"
        nameField.font = Fonts.ui(.sansMedium, 16)
        nameField.autocapitalizationType = .sentences
        nameField.returnKeyType = .done
        nameField.delegate = self
        nameField.accessibilityIdentifier = "new-agent-name"
        nameField.addAction(UIAction { [weak self] _ in
            self?.updateCreate()
            self?.updateLook()
        }, for: .editingChanged)
        updateLook()
        directiveView.font = Fonts.ui(.sans, 16)
        directiveView.backgroundColor = .clear
        directiveView.textColor = Palette.text
        directiveView.accessibilityIdentifier = "new-agent-directive"
        hosts = (app.client?.executionDevices() ?? []).filter { $0.online && !$0.id.hasPrefix("cloud-") }
        pickHost(hosts.first?.id)
    }

    private var projects: [ProjectView] {
        (app.client?.projects() ?? []).filter { $0.deviceId == hostId }
    }

    private func pickHost(_ id: String?) {
        guard id != hostId || harnesses.isEmpty else { return }
        hostId = id
        picked = []
        harness = nil
        model = nil
        harnesses = []
        models = []
        reload()
        guard let id, let client = app.client else { return }
        Task { @MainActor [weak self] in
            let offered = await client.listHarnesses(deviceId: id).filter(\.offered)
            guard let self, self.hostId == id else { return }
            self.harnesses = offered
            self.pickHarness(offered.first?.id)
        }
    }

    private func pickHarness(_ id: String?) {
        harness = id
        model = nil
        models = []
        reload()
        guard let id, let host = hostId, let client = app.client else { return }
        Task { @MainActor [weak self] in
            let list = await client.listModels(deviceId: host, harness: id)
            guard let self, self.harness == id else { return }
            self.models = list
            self.model = list.first?.id
            self.reload()
        }
    }

    private func reload() {
        tableView.reloadData()
        updateCreate()
    }

    /// Why the form can't be sent yet, if it can't.
    private var problem: String? {
        if nameField.text?.trimmingCharacters(in: .whitespaces).isEmpty ?? true { return "Name the Agent." }
        if hostId == nil { return "No machine is online to host an Agent." }
        if harness == nil { return "Pick a harness for the coordinator." }
        return nil
    }

    private func updateLook() {
        lookTile.configure(.draft(icon: icon, tint: tint, name: nameField.text ?? ""))
    }

    private func pickLook() {
        let picker = AgentLookViewController(icon: icon, tint: tint, name: nameField.text ?? "") { [weak self] pick in
            switch pick {
            case let .icon(name): self?.icon = name
            case let .tint(key): self?.tint = key
            }
            self?.updateLook()
        }
        navigationController?.pushViewController(picker, animated: true)
    }

    private func updateCreate() {
        navigationItem.rightBarButtonItem?.isEnabled = problem == nil && !creating
    }

    private func create() {
        guard problem == nil, let host = hostId, let harness, let client = app.client else { return }
        creating = true
        updateCreate()
        let name = nameField.text ?? ""
        let config = ChatConfig(harness: harness, model: model, reasoning: nil, modelOptions: [:], sandbox: .workspaceWrite)
        let spaces = picked, autonomy = autonomy, directive = directiveView.text ?? "", icon = icon, tint = tint
        Task { @MainActor [weak self] in
            do {
                let created = try await client.createAgent(deviceId: host, name: name, spaceIds: spaces, coordinator: config, autonomy: autonomy, directive: directive, icon: icon, tint: tint)
                let presenter = self?.presentingViewController
                presenter?.dismiss(animated: true) {
                    if let url = URL(string: "zeron://open/chat/\(created.chatId)") { DeepLinkRouter.shared.open(url) }
                }
            } catch {
                self?.creating = false
                self?.updateCreate()
                let message = HostRelay.relayError(error, method: "CreateAgent").localizedDescription
                let alert = UIAlertController(title: "Couldn't create the Agent", message: message, preferredStyle: .alert)
                alert.addAction(UIAlertAction(title: "OK", style: .default))
                self?.present(alert, animated: true)
            }
        }
    }

    // MARK: Table

    override func numberOfSections(in tableView: UITableView) -> Int { Section.allCases.count }

    override func tableView(_ tableView: UITableView, titleForHeaderInSection section: Int) -> String? {
        Section(rawValue: section)?.header
    }

    override func tableView(_ tableView: UITableView, titleForFooterInSection section: Int) -> String? {
        switch Section(rawValue: section) {
        case .projects: projects.isEmpty ? "This machine has no projects. The Agent can still run in its home folder." : "An Agent's projects all live on its host."
        case .autonomy: "Merges always wait for you."
        default: nil
        }
    }

    override func tableView(_ tableView: UITableView, willDisplayHeaderView view: UIView, forSection section: Int) {
        AgentTableStyle.header(view)
    }

    override func tableView(_ tableView: UITableView, willDisplayFooterView view: UIView, forSection section: Int) {
        AgentTableStyle.footer(view)
    }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        switch Section(rawValue: section)! {
        case .name: 2
        case .host, .directive: 1
        case .projects: projects.count
        case .coordinator: 2
        case .autonomy: 3
        }
    }

    override func tableView(_ tableView: UITableView, heightForRowAt indexPath: IndexPath) -> CGFloat {
        Section(rawValue: indexPath.section) == .directive ? 120 : UITableView.automaticDimension
    }

    private static let autonomies: [AgentAutonomy] = [.cautious, .pragmatic, .autonomous]

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let cell = tableView.dequeueReusableCell(withIdentifier: "cell", for: indexPath)
        cell.contentView.subviews.filter { $0 === nameField || $0 === directiveView }.forEach { $0.removeFromSuperview() }
        cell.contentConfiguration = nil
        cell.accessoryType = .none
        cell.accessoryView = nil
        cell.accessibilityIdentifier = nil
        cell.selectionStyle = .default
        cell.backgroundColor = Palette.elevated
        var c = UIListContentConfiguration.valueCell()
        c.textProperties.font = Fonts.ui(.sansMedium, 16)
        c.secondaryTextProperties.font = Fonts.ui(.sans, 15)
        c.secondaryTextProperties.color = Palette.secondary
        switch Section(rawValue: indexPath.section)! {
        case .name where indexPath.row == 1:
            c.text = "Icon and colour"
            cell.accessoryView = lookTile
            cell.accessibilityIdentifier = "new-agent-look"
        case .name:
            embed(nameField, in: cell, height: 44)
            cell.selectionStyle = .none
            return cell
        case .directive:
            embed(directiveView, in: cell, height: 120)
            cell.selectionStyle = .none
            return cell
        case .host:
            let host = hosts.first { $0.id == hostId }
            c.text = host?.name ?? "No machine online"
            cell.accessoryType = hosts.count > 1 ? .disclosureIndicator : .none
        case .projects:
            let project = projects[indexPath.row]
            c = UIListContentConfiguration.subtitleCell()
            c.text = project.name
            c.textProperties.font = Fonts.ui(.sansMedium, 16)
            c.secondaryText = project.path
            c.secondaryTextProperties.font = Fonts.ui(.sans, 13)
            c.secondaryTextProperties.color = Palette.tertiary
            cell.accessoryType = picked.contains(project.id) ? .checkmark : .none
        case .coordinator:
            if indexPath.row == 0 {
                c.text = "Harness"
                c.secondaryText = harnesses.first { $0.id == harness }?.label ?? (hostId == nil ? "—" : "Loading…")
            } else {
                c.text = "Model"
                c.secondaryText = models.first { $0.id == model }?.label ?? (harness == nil ? "—" : "Default")
            }
            cell.accessoryType = .disclosureIndicator
        case .autonomy:
            let option = Self.autonomies[indexPath.row]
            c = UIListContentConfiguration.cell()
            c.text = agentAutonomyLabel(autonomy: option)
            c.textProperties.font = Fonts.ui(.sansMedium, 16)
            cell.accessoryType = option == autonomy ? .checkmark : .none
        }
        cell.contentConfiguration = c
        return cell
    }

    private func embed(_ field: UIView, in cell: UITableViewCell, height: CGFloat) {
        field.translatesAutoresizingMaskIntoConstraints = false
        cell.contentView.addSubview(field)
        NSLayoutConstraint.activate([
            field.leadingAnchor.constraint(equalTo: cell.contentView.layoutMarginsGuide.leadingAnchor),
            field.trailingAnchor.constraint(equalTo: cell.contentView.layoutMarginsGuide.trailingAnchor),
            field.topAnchor.constraint(equalTo: cell.contentView.topAnchor, constant: 4),
            field.bottomAnchor.constraint(equalTo: cell.contentView.bottomAnchor, constant: -4),
            field.heightAnchor.constraint(greaterThanOrEqualToConstant: height - 8),
        ])
    }

    override func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        tableView.deselectRow(at: indexPath, animated: true)
        let cell = tableView.cellForRow(at: indexPath)
        switch Section(rawValue: indexPath.section)! {
        case .name where indexPath.row == 1:
            pickLook()
        case .host where hosts.count > 1:
            choose("Host", hosts.map { ($0.id, $0.name) }, from: cell) { [weak self] in self?.pickHost($0) }
        case .projects:
            let id = projects[indexPath.row].id
            if let at = picked.firstIndex(of: id) { picked.remove(at: at) } else { picked.append(id) }
            reload()
        case .coordinator where indexPath.row == 0:
            choose("Harness", harnesses.map { ($0.id, $0.label) }, from: cell) { [weak self] in self?.pickHarness($0) }
        case .coordinator:
            choose("Model", models.map { ($0.id, $0.label) }, from: cell) { [weak self] in
                self?.model = $0
                self?.reload()
            }
        case .autonomy:
            autonomy = Self.autonomies[indexPath.row]
            reload()
        default:
            break
        }
    }

    private func choose(_ title: String, _ options: [(String, String)], from cell: UITableViewCell?, picked: @escaping (String) -> Void) {
        guard !options.isEmpty else { return }
        let sheet = UIAlertController(title: title, message: nil, preferredStyle: .actionSheet)
        for (id, label) in options {
            sheet.addAction(UIAlertAction(title: label, style: .default) { _ in picked(id) })
        }
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        sheet.popoverPresentationController?.sourceView = cell ?? view
        present(sheet, animated: true)
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        textField.resignFirstResponder()
        return true
    }
}
