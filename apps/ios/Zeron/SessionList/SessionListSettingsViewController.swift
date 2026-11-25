import UIKit

/// Settings → Appearance → Session List: the desktop sidebar's View menu (Organize, Sort,
/// Show, Compact, Status dot, Title first). The choices belong to the
/// account, so a change here reaches every signed-in device, and one made on
/// the desktop shows here.
final class SessionListSettingsViewController: UIViewController, UICollectionViewDelegate {
    private let app: AppModel
    private var collectionView: UICollectionView!
    private var dataSource: UICollectionViewDiffableDataSource<String, Row>!
    private var token: AnyObject?

    private struct Row: Hashable {
        let id: String
        let title: String
        var symbol: String
        var accessory: Accessory

        enum Accessory: Hashable {
            case check(Bool)
            case toggle(Bool)
        }
    }

    private static let organizations: [(ListOrganization, String, String)] = [
        (.inOneList, "None", "list.bullet"),
        (.byProject, "By project", "folder"),
        (.byDevice, "By device", "laptopcomputer"),
        (.byLastUpdated, "Last updated", "clock"),
        (.byCreated, "Created", "calendar"),
        (.byStatus, "Status", "circle.dashed"),
    ]

    private static let sorts: [(ListSort, String, String)] = [
        (.lastUpdated, "Last updated", "clock"),
        (.created, "Created", "calendar"),
    ]

    /// `(id, title, symbol, value, patch)` for every switch.
    private static let switches: [(String, String, String, KeyPath<SessionListDisplayView, Bool>, (Bool) -> SessionListPatch)] = [
        ("project", "Workspace", "folder", \.showProjectLabel, { SessionListPatch(showProjectLabel: $0) }),
        ("machine", "Machine", "laptopcomputer", \.showMachineLabel, { SessionListPatch(showMachineLabel: $0) }),
        ("harness", "Harness", "cpu", \.showHarness, { SessionListPatch(showHarness: $0) }),
        ("icon", "Project icon", "square.grid.2x2", \.showProjectIcon, { SessionListPatch(showProjectIcon: $0) }),
        ("branch", "Branch", "arrow.triangle.branch", \.showBranch, { SessionListPatch(showBranch: $0) }),
        ("pr", "Pull request", "arrow.triangle.pull", \.showPullRequest, { SessionListPatch(showPullRequest: $0) }),
        ("activity", "Activity", "clock", \.showActivity, { SessionListPatch(showActivity: $0) }),
        ("sideChats", "Side chats", "arrow.turn.down.right", \.showSideChats, { SessionListPatch(showSideChats: $0) }),
    ]

    private static let layouts: [(String, String, String, KeyPath<SessionListDisplayView, Bool>, (Bool) -> SessionListPatch)] = [
        ("compact", "Compact", "rectangle.compress.vertical", \.compact, { SessionListPatch(compact: $0) }),
        ("statusDot", "Status dot", "circle.fill", \.statusDot, { SessionListPatch(statusDot: $0) }),
        ("titleFirst", "Title first", "textformat", \.titleFirst, { SessionListPatch(titleFirst: $0) }),
    ]

    init(app: AppModel) {
        self.app = app
        super.init(nibName: nil, bundle: nil)
        title = "Session List"
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.largeTitleDisplayMode = .never
        var config = UICollectionLayoutListConfiguration(appearance: .insetGrouped)
        config.backgroundColor = .clear
        config.headerMode = .supplementary
        config.footerMode = .supplementary
        collectionView = UICollectionView(frame: view.bounds, collectionViewLayout: UICollectionViewCompositionalLayout.list(using: config))
        collectionView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        collectionView.backgroundColor = .clear
        collectionView.delegate = self
        view.addSubview(collectionView)

        let cell = UICollectionView.CellRegistration<UICollectionViewListCell, Row> { [weak self] cell, _, row in
            var c = UIListContentConfiguration.cell()
            c.text = row.title
            c.textProperties.font = Fonts.ui(.sansMedium, 16)
            c.textProperties.color = Palette.text
            c.image = UIImage(systemName: row.symbol)
            c.imageProperties.tintColor = Palette.secondary
            cell.contentConfiguration = c
            var bg = UIBackgroundConfiguration.listGroupedCell()
            bg.backgroundColor = Palette.elevated
            cell.backgroundConfiguration = bg
            switch row.accessory {
            case let .check(on):
                cell.accessories = on ? [.checkmark(options: .init(tintColor: Palette.accent))] : []
            case let .toggle(on):
                let toggle = UISwitch()
                toggle.isOn = on
                toggle.onTintColor = Palette.accent
                toggle.accessibilityIdentifier = "toggle-\(row.id)"
                toggle.addAction(UIAction { [weak self, weak toggle] _ in
                    self?.toggled(row.id, toggle?.isOn ?? false)
                }, for: .valueChanged)
                cell.accessories = [.customView(configuration: .init(customView: toggle, placement: .trailing()))]
            }
            cell.accessibilityIdentifier = "session-list-\(row.id)"
        }
        let header = UICollectionView.SupplementaryRegistration<UICollectionViewListCell>(elementKind: UICollectionView.elementKindSectionHeader) { [weak self] view, _, path in
            var c = UIListContentConfiguration.groupedHeader()
            c.text = self?.dataSource.snapshot().sectionIdentifiers[path.section]
            view.contentConfiguration = c
        }
        let footer = UICollectionView.SupplementaryRegistration<UICollectionViewListCell>(elementKind: UICollectionView.elementKindSectionFooter) { [weak self] view, _, path in
            var c = UIListContentConfiguration.groupedFooter()
            let last = (self?.dataSource.snapshot().numberOfSections ?? 0) - 1
            c.text = path.section == last ? "Shared with your other devices." : nil
            view.contentConfiguration = c
        }
        dataSource = UICollectionViewDiffableDataSource(collectionView: collectionView) { cv, path, row in
            cv.dequeueConfiguredReusableCell(using: cell, for: path, item: row)
        }
        dataSource.supplementaryViewProvider = { cv, kind, path in
            kind == UICollectionView.elementKindSectionHeader
                ? cv.dequeueConfiguredReusableSupplementary(using: header, for: path)
                : cv.dequeueConfiguredReusableSupplementary(using: footer, for: path)
        }
        reload()
        // Another device changed a choice.
        token = app.observe { [weak self] in self?.reload() }
    }

    private var display: SessionListDisplayView? { app.client?.sessionListDisplay() }

    private func reload() {
        guard let d = display else { return }
        var s = NSDiffableDataSourceSnapshot<String, Row>()
        s.appendSections(["Organize"])
        s.appendItems(Self.organizations.map { o, title, symbol in
            Row(id: "organize:\(title)", title: title, symbol: symbol, accessory: .check(d.organization == o))
        })
        s.appendSections(["Sort"])
        s.appendItems(Self.sorts.map { o, title, symbol in
            Row(id: "sort:\(title)", title: title, symbol: symbol, accessory: .check(d.sort == o))
        })
        s.appendSections(["Show"])
        s.appendItems(Self.switches.map { id, title, symbol, value, _ in
            Row(id: id, title: title, symbol: symbol, accessory: .toggle(d[keyPath: value]))
        })
        s.appendSections(["Layout"])
        s.appendItems(Self.layouts.map { id, title, symbol, value, _ in
            Row(id: id, title: title, symbol: symbol, accessory: .toggle(d[keyPath: value]))
        })
        dataSource.apply(s, animatingDifferences: false)
    }

    private func toggled(_ id: String, _ on: Bool) {
        guard let entry = (Self.switches + Self.layouts).first(where: { $0.0 == id }) else { return }
        app.setSessionList(entry.4(on))
    }

    func collectionView(_ collectionView: UICollectionView, didSelectItemAt path: IndexPath) {
        collectionView.deselectItem(at: path, animated: true)
        guard let row = dataSource.itemIdentifier(for: path) else { return }
        if let o = Self.organizations.first(where: { "organize:\($0.1)" == row.id }) {
            app.setSessionList(SessionListPatch(organization: o.0))
        } else if let o = Self.sorts.first(where: { "sort:\($0.1)" == row.id }) {
            app.setSessionList(SessionListPatch(sort: o.0))
        }
        UISelectionFeedbackGenerator().selectionChanged()
        reload()
    }

    func collectionView(_ collectionView: UICollectionView, shouldSelectItemAt path: IndexPath) -> Bool {
        if case .check = dataSource.itemIdentifier(for: path)?.accessory { return true }
        return false
    }
}
