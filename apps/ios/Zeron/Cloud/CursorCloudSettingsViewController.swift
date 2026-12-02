import UIKit

/// Settings → Cloud → Cursor Cloud: the Cursor API keys behind this
/// account's Cursor Cloud agents, projects and Grok Bots. Add a key (it goes
/// to the edge once and is never shown or logged again), sync an account,
/// remove one, and start a new project, agent or bot.
final class CursorCloudSettingsViewController: UIViewController, UICollectionViewDelegate {
    private let app: AppModel
    private var collectionView: UICollectionView!
    private var dataSource: UICollectionViewDiffableDataSource<String, Row>!
    private var token: AnyObject?
    /// Accounts being synced now, by slot ("" = all).
    private var syncing = Set<String>()

    struct Row: Hashable {
        let id: String
        let title: String
        var subtitle: String?
        var symbol: String?
        var tint: UIColor = Palette.text
        var subtitleTint: UIColor = Palette.secondary
        var busy = false
        var disclosure = false
    }

    private enum Section {
        static let status = "status"
        static let accounts = "Accounts"
        static let create = "Create"
    }

    init(app: AppModel) {
        self.app = app
        super.init(nibName: nil, bundle: nil)
        title = "Cursor Cloud"
    }

    required init?(coder: NSCoder) { fatalError() }

    @MainActor private var cursor: CursorCloudStore { app.cursor }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.largeTitleDisplayMode = .never
        var config = UICollectionLayoutListConfiguration(appearance: .insetGrouped)
        config.backgroundColor = .clear
        config.headerMode = .supplementary
        config.footerMode = .supplementary
        config.trailingSwipeActionsConfigurationProvider = { [weak self] path in self?.trailingSwipe(path) }
        collectionView = UICollectionView(frame: view.bounds, collectionViewLayout: UICollectionViewCompositionalLayout.list(using: config))
        collectionView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        collectionView.backgroundColor = .clear
        collectionView.delegate = self
        collectionView.refreshControl = UIRefreshControl(frame: .zero, primaryAction: UIAction { [weak self] _ in
            self?.syncAll(fromPull: true)
        })
        view.addSubview(collectionView)

        let cell = UICollectionView.CellRegistration<UICollectionViewListCell, Row> { cell, _, row in
            var c = UIListContentConfiguration.subtitleCell()
            c.text = row.title
            c.textProperties.font = Fonts.ui(.sansMedium, 16)
            c.textProperties.color = row.tint
            c.secondaryText = row.subtitle
            c.secondaryTextProperties.font = Fonts.ui(.sans, 13)
            c.secondaryTextProperties.color = row.subtitleTint
            c.image = row.symbol.flatMap { CloudUI.symbol($0) }
            c.imageProperties.tintColor = row.tint
            c.imageProperties.maximumSize = CGSize(width: 22, height: 22)
            c.imageProperties.reservedLayoutSize = CGSize(width: 28, height: 28)
            cell.contentConfiguration = c
            var bg = UIBackgroundConfiguration.listGroupedCell()
            bg.backgroundColor = Palette.elevated
            cell.backgroundConfiguration = bg
            var accessories: [UICellAccessory] = []
            if row.busy {
                let spinner = UIActivityIndicatorView(style: .medium)
                spinner.startAnimating()
                accessories.append(.customView(configuration: .init(customView: spinner, placement: .trailing())))
            }
            if row.disclosure { accessories.append(.disclosureIndicator()) }
            cell.accessories = accessories
            cell.accessibilityIdentifier = "cursor-\(row.id)"
        }
        let headerReg = UICollectionView.SupplementaryRegistration<UICollectionViewListCell>(elementKind: UICollectionView.elementKindSectionHeader) { [weak self] view, _, path in
            var c = UIListContentConfiguration.groupedHeader()
            let id = self?.dataSource.snapshot().sectionIdentifiers[path.section] ?? ""
            c.text = id == Section.status ? nil : id
            view.contentConfiguration = c
        }
        let footerReg = UICollectionView.SupplementaryRegistration<UICollectionViewListCell>(elementKind: UICollectionView.elementKindSectionFooter) { [weak self] view, _, path in
            var c = UIListContentConfiguration.groupedFooter()
            switch self?.dataSource.snapshot().sectionIdentifiers[path.section] {
            case Section.accounts:
                c.text = "Each Cursor API key is one account. Keys go to your Zeron server once, are stored encrypted, and are never shown again. Create one at cursor.com/dashboard."
            default: c.text = nil
            }
            view.contentConfiguration = c
        }
        dataSource = UICollectionViewDiffableDataSource(collectionView: collectionView) { cv, path, row in
            cv.dequeueConfiguredReusableCell(using: cell, for: path, item: row)
        }
        dataSource.supplementaryViewProvider = { cv, kind, path in
            kind == UICollectionView.elementKindSectionHeader
                ? cv.dequeueConfiguredReusableSupplementary(using: headerReg, for: path)
                : cv.dequeueConfiguredReusableSupplementary(using: footerReg, for: path)
        }
        token = cursor.observe { [weak self] in self?.reload() }
        reload()
        cursor.refresh()
    }

    // MARK: Rows

    private static func lastSync(_ ms: Int64?) -> String {
        guard let ms else { return "Not synced yet" }
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .abbreviated
        return "Synced " + formatter.localizedString(for: Date(timeIntervalSince1970: Double(ms) / 1000), relativeTo: Date())
    }

    private func accountRow(_ account: CursorCloudAccountInfo) -> Row {
        var detail: [String] = []
        if account.displayName != account.email, let email = account.email { detail.append(email) }
        if let key = account.apiKeyName, !key.isEmpty { detail.append("Key \(key)") }
        detail.append(Self.lastSync(account.lastSyncAtMs))
        detail.append("\(account.projects) projects · \(account.agents) agents · \(account.bots) bots")
        var subtitle = detail.joined(separator: "\n")
        var tint = Palette.secondary
        if let error = account.lastError, !error.isEmpty {
            subtitle += "\n" + error
            tint = Palette.warning
        }
        return Row(
            id: "account:\(account.slotId)",
            title: account.displayName,
            subtitle: subtitle,
            symbol: account.lastError?.isEmpty == false ? "exclamationmark.triangle" : "key",
            tint: account.lastError?.isEmpty == false ? Palette.warning : Palette.text,
            subtitleTint: tint,
            busy: syncing.contains(account.slotId) || syncing.contains("")
        )
    }

    private func reload() {
        if !cursor.loading && syncing.isEmpty { collectionView.refreshControl?.endRefreshing() }
        var s = NSDiffableDataSourceSnapshot<String, Row>()
        if let error = cursor.error, !cursor.loaded {
            s.appendSections([Section.status])
            s.appendItems([Row(id: "unavailable", title: "Cursor Cloud isn't available", subtitle: error + "\nTap to try again.", symbol: "exclamationmark.triangle", tint: Palette.secondary)])
        }
        s.appendSections([Section.accounts])
        var accounts = cursor.accounts.map(accountRow)
        let full = cursor.maxAccounts > 0 && cursor.accounts.count >= cursor.maxAccounts
        if full {
            accounts.append(Row(id: "full", title: "Account limit reached", subtitle: "Up to \(cursor.maxAccounts) Cursor accounts. Remove one to add another.", symbol: "info.circle", tint: Palette.secondary))
        } else {
            accounts.append(Row(id: "add", title: "Add API Key…", subtitle: cursor.accounts.isEmpty ? "Connect a Cursor account (crsr_…)" : nil, symbol: "plus.circle", tint: Palette.accent))
        }
        if !cursor.accounts.isEmpty {
            accounts.append(Row(id: "sync", title: "Sync Now", subtitle: "Re-read projects, agents and bots from Cursor", symbol: "arrow.triangle.2.circlepath", tint: Palette.text, busy: syncing.contains("")))
        }
        s.appendItems(accounts)
        if !cursor.accounts.isEmpty {
            s.appendSections([Section.create])
            s.appendItems([
                Row(id: "new:bot", title: "New Grok Bot…", subtitle: "A bot that works on its own", symbol: "sparkles"),
                Row(id: "new:agent", title: "New Cloud Agent…", subtitle: "Runs in Cursor's cloud on a repository", symbol: "cloud"),
                Row(id: "new:project", title: "New Cloud Project…", subtitle: "A coordinator that runs agents for you", symbol: "square.stack.3d.up"),
            ])
        }
        dataSource.apply(s, animatingDifferences: false)
    }

    // MARK: Actions

    func collectionView(_ cv: UICollectionView, didSelectItemAt path: IndexPath) {
        cv.deselectItem(at: path, animated: true)
        guard let row = dataSource.itemIdentifier(for: path) else { return }
        switch row.id {
        case "unavailable": cursor.refresh()
        case "add": promptAddKey()
        case "sync": syncAll(fromPull: false)
        case "new:bot": BotsHome.promptNew(from: self, app: app)
        case "new:agent": promptCreate(agent: true)
        case "new:project": promptCreate(agent: false)
        case let id where id.hasPrefix("account:"):
            if let account = cursor.account(slot: String(id.dropFirst("account:".count))) {
                accountActions(account, from: cv.cellForItem(at: path))
            }
        default: break
        }
    }

    private func trailingSwipe(_ path: IndexPath) -> UISwipeActionsConfiguration? {
        guard let row = dataSource.itemIdentifier(for: path), row.id.hasPrefix("account:"),
              let account = cursor.account(slot: String(row.id.dropFirst("account:".count))) else { return nil }
        let remove = UIContextualAction(style: .destructive, title: "Remove") { [weak self] _, _, done in
            guard let self else { return done(false) }
            self.confirmRemove(account, done: done)
        }
        remove.image = UIImage(systemName: "trash.fill")
        let sync = UIContextualAction(style: .normal, title: "Sync") { [weak self] _, _, done in
            self?.sync(account)
            done(true)
        }
        sync.image = UIImage(systemName: "arrow.triangle.2.circlepath")
        sync.backgroundColor = Palette.accent
        return UISwipeActionsConfiguration(actions: [remove, sync])
    }

    private func accountActions(_ account: CursorCloudAccountInfo, from source: UIView?) {
        let sheet = UIAlertController(title: account.displayName, message: account.lastError, preferredStyle: .actionSheet)
        sheet.addAction(UIAlertAction(title: "Sync Now", style: .default) { [weak self] _ in self?.sync(account) })
        sheet.addAction(UIAlertAction(title: "Remove Account", style: .destructive) { [weak self] _ in self?.confirmRemove(account, done: { _ in }) })
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        sheet.popoverPresentationController?.sourceView = source
        present(sheet, animated: true)
    }

    private func promptAddKey() {
        let alert = UIAlertController(title: "Add Cursor API Key", message: "From cursor.com/dashboard. It's sent to your Zeron server once and never shown again.", preferredStyle: .alert)
        alert.addTextField {
            $0.placeholder = "crsr_…"
            $0.isSecureTextEntry = true
            $0.autocapitalizationType = .none
            $0.autocorrectionType = .no
            $0.spellCheckingType = .no
            $0.accessibilityIdentifier = "cursor-api-key"
        }
        alert.addTextField {
            $0.placeholder = "Label (optional)"
            $0.autocapitalizationType = .words
            $0.accessibilityIdentifier = "cursor-api-key-label"
        }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Add", style: .default) { [weak self, weak alert] _ in
            guard let self else { return }
            let key = alert?.textFields?[0].text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let label = alert?.textFields?[1].text?.trimmingCharacters(in: .whitespacesAndNewlines)
            alert?.textFields?[0].text = nil
            guard !key.isEmpty else { return }
            self.addKey(key, label: label?.isEmpty == true ? nil : label)
        })
        present(alert, animated: true)
    }

    private func addKey(_ key: String, label: String?) {
        Toast.show("Adding the account…", in: view.window)
        Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                let added = try await app.addCursorAccount(apiKey: key, label: label)
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                let name = added.account.displayName
                if added.deduplicated {
                    Toast.show("\(name) was already added", in: view.window)
                } else if let error = added.sync?.errorMessage, !error.isEmpty {
                    Toast.show("Added \(name), but syncing failed: \(error)", in: view.window)
                } else {
                    Toast.show("Added \(name)", in: view.window)
                }
            } catch {
                CursorCloud.showError(error, title: "Couldn't add the account", from: self)
            }
        }
    }

    private func confirmRemove(_ account: CursorCloudAccountInfo, done: @escaping (Bool) -> Void) {
        let alert = UIAlertController(
            title: "Remove \(account.displayName)?",
            message: "Its projects, agents and bots leave your devices. Nothing is deleted at Cursor.",
            preferredStyle: .alert
        )
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in done(false) })
        alert.addAction(UIAlertAction(title: "Remove", style: .destructive) { [weak self] _ in
            guard let self else { return done(false) }
            Task { @MainActor in
                do {
                    try await self.app.removeCursorAccount(slot: account.slotId)
                    done(true)
                } catch {
                    done(false)
                    CursorCloud.showError(error, title: "Couldn't remove the account", from: self)
                }
            }
        })
        present(alert, animated: true)
    }

    private func sync(_ account: CursorCloudAccountInfo) {
        syncing.insert(account.slotId)
        reload()
        Task { @MainActor [weak self] in
            guard let self else { return }
            defer {
                syncing.remove(account.slotId)
                reload()
            }
            do {
                try await app.syncCursorAccounts(slot: account.slotId)
            } catch {
                CursorCloud.showError(error, title: "Couldn't sync", from: self)
            }
        }
    }

    private func syncAll(fromPull: Bool) {
        guard !syncing.contains("") else { return }
        guard !cursor.accounts.isEmpty else {
            cursor.refresh()
            if fromPull { collectionView.refreshControl?.endRefreshing() }
            return
        }
        syncing.insert("")
        reload()
        Task { @MainActor [weak self] in
            guard let self else { return }
            defer {
                syncing.remove("")
                collectionView.refreshControl?.endRefreshing()
                reload()
            }
            do {
                let results = try await app.syncCursorAccounts()
                if let failed = results.first(where: { $0.errorMessage?.isEmpty == false }), let message = failed.errorMessage {
                    Toast.show("Sync failed: \(message)", in: view.window)
                }
            } catch {
                CursorCloud.showError(error, title: "Couldn't sync", from: self)
            }
        }
    }

    // MARK: Creating

    private func promptCreate(agent: Bool) {
        CursorCloud.pickAccount(app: app, from: self) { [weak self] account in
            self?.promptCreateDetails(agent: agent, account: account)
        }
    }

    private func promptCreateDetails(agent: Bool, account: CursorCloudAccountInfo) {
        let alert = UIAlertController(
            title: agent ? "New Cloud Agent" : "New Cloud Project",
            message: app.cursor.hasSeveralAccounts ? "On \(account.displayName)" : nil,
            preferredStyle: .alert
        )
        if !agent {
            alert.addTextField {
                $0.placeholder = "Name"
                $0.autocapitalizationType = .words
            }
        }
        alert.addTextField {
            $0.placeholder = agent ? "What should it do?" : "First task (optional)"
            $0.autocapitalizationType = .sentences
        }
        alert.addTextField {
            $0.placeholder = "Repository URL (optional)"
            $0.keyboardType = .URL
            $0.autocapitalizationType = .none
            $0.autocorrectionType = .no
        }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Create", style: .default) { [weak self, weak alert] _ in
            guard let self, let fields = alert?.textFields else { return }
            let text = fields.map { $0.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "" }
            let name = agent ? "" : text[0]
            let prompt = agent ? text[0] : text[1]
            let repo = agent ? text[1] : text[2]
            if agent, prompt.isEmpty { return }
            if !agent, name.isEmpty { return }
            self.create(agent: agent, name: name, prompt: prompt, repo: repo, slot: account.slotId)
        })
        present(alert, animated: true)
    }

    private func create(agent: Bool, name: String, prompt: String, repo: String, slot: String) {
        Toast.show(agent ? "Starting the agent…" : "Creating the project…", in: view.window)
        Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                let opened: String?
                if agent {
                    let created = try await app.createCursorAgent(name: nil, prompt: prompt, repoUrl: repo.isEmpty ? nil : repo, slot: slot)
                    opened = app.row(created.chatId) == nil ? nil : created.chatId
                } else {
                    let created = try await app.createCursorProject(name: name, prompt: prompt.isEmpty ? nil : prompt, repoUrl: repo.isEmpty ? nil : repo, slot: slot)
                    opened = created.coordinatorChatId.flatMap { app.row($0) == nil ? nil : $0 }
                }
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                if let opened {
                    CursorCloud.open(opened)
                } else {
                    Toast.show("Created. It will appear in your sessions shortly.", in: view.window)
                }
            } catch {
                CursorCloud.showError(error, title: agent ? "Couldn't start the agent" : "Couldn't create the project", from: self)
            }
        }
    }
}
