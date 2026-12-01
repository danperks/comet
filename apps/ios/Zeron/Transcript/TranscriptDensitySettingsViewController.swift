import UIKit

/// Settings → Appearance → Tool Calls & Thinking: desktop's synced transcript
/// density picker (Summary / In progress / Full / Expanded). Changes sync
/// across devices via `RegistryDoc` (`preferences/transcript`) and re-layout
/// open transcripts live.
final class TranscriptDensitySettingsViewController: UIViewController, UICollectionViewDelegate {
    private let app: AppModel
    private(set) var collectionView: UICollectionView!
    private var dataSource: UICollectionViewDiffableDataSource<Int, Row>!
    private var token: AnyObject?

    private struct Row: Hashable {
        let level: TranscriptDensity
        let selected: Bool
    }

    init(app: AppModel) {
        self.app = app
        super.init(nibName: nil, bundle: nil)
        title = "Tool Calls & Thinking"
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.largeTitleDisplayMode = .never
        var config = UICollectionLayoutListConfiguration(appearance: .insetGrouped)
        config.backgroundColor = .clear
        config.footerMode = .supplementary
        collectionView = UICollectionView(
            frame: view.bounds,
            collectionViewLayout: UICollectionViewCompositionalLayout.list(using: config)
        )
        collectionView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        collectionView.backgroundColor = .clear
        collectionView.delegate = self
        view.addSubview(collectionView)

        let cell = UICollectionView.CellRegistration<UICollectionViewListCell, Row> { cell, _, row in
            var c = UIListContentConfiguration.subtitleCell()
            c.text = TranscriptDensitySettings.label(row.level)
            c.textProperties.font = Fonts.ui(.sansMedium, 16)
            c.textProperties.color = Palette.text
            c.secondaryText = TranscriptDensitySettings.description(row.level)
            c.secondaryTextProperties.font = Fonts.ui(.sans, 13)
            c.secondaryTextProperties.color = Palette.secondary
            c.secondaryTextProperties.numberOfLines = 0
            c.textToSecondaryTextVerticalPadding = 3
            cell.contentConfiguration = c
            var bg = UIBackgroundConfiguration.listCell()
            bg.backgroundColor = Palette.elevated
            cell.backgroundConfiguration = bg
            cell.accessories = row.selected ? [.checkmark(options: .init(tintColor: Palette.accent))] : []
            cell.accessibilityIdentifier = "transcript-density-\(TranscriptDensitySettings.key(row.level))"
        }
        let footer = UICollectionView.SupplementaryRegistration<UICollectionViewListCell>(
            elementKind: UICollectionView.elementKindSectionFooter
        ) { view, _, _ in
            var c = UIListContentConfiguration.footer()
            c.text = "Shared with your other devices."
            view.contentConfiguration = c
        }
        dataSource = UICollectionViewDiffableDataSource(collectionView: collectionView) { cv, path, row in
            cv.dequeueConfiguredReusableCell(using: cell, for: path, item: row)
        }
        dataSource.supplementaryViewProvider = { cv, _, path in
            cv.dequeueConfiguredReusableSupplementary(using: footer, for: path)
        }
        reload()
        // Another device changed the account's density: update checkmark live.
        token = app.observe { [weak self] in self?.reload() }
    }

    private func reload() {
        let current = app.transcriptDensity
        var s = NSDiffableDataSourceSnapshot<Int, Row>()
        s.appendSections([0])
        s.appendItems(TranscriptDensitySettings.allLevels.map { level in
            Row(level: level, selected: level == current)
        })
        dataSource.apply(s, animatingDifferences: false)
    }

    /// Selected level currently reflected in the list (for unit tests).
    var displayedSelection: TranscriptDensity? {
        dataSource?.snapshot().itemIdentifiers.first(where: \.selected)?.level
    }

    func collectionView(_ collectionView: UICollectionView, didSelectItemAt path: IndexPath) {
        collectionView.deselectItem(at: path, animated: true)
        guard let row = dataSource.itemIdentifier(for: path) else { return }
        app.setTranscriptDensity(row.level)
        UISelectionFeedbackGenerator().selectionChanged()
        reload()
    }
}
