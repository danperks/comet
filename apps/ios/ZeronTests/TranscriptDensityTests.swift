import XCTest
@testable import Zeron

final class TranscriptDensityTests: XCTestCase {
    private var savedDensity: String?

    override func setUp() {
        super.setUp()
        savedDensity = UserDefaults.standard.string(forKey: TranscriptDensitySettings.defaultsKey)
        UserDefaults.standard.removeObject(forKey: TranscriptDensitySettings.defaultsKey)
    }

    override func tearDown() {
        if let savedDensity {
            UserDefaults.standard.set(savedDensity, forKey: TranscriptDensitySettings.defaultsKey)
        } else {
            UserDefaults.standard.removeObject(forKey: TranscriptDensitySettings.defaultsKey)
        }
        super.tearDown()
    }

    func testAllLevelsMatchDesktopOrderKeysLabelsAndDescriptions() {
        XCTAssertEqual(TranscriptDensitySettings.allLevels, [.summary, .inProgress, .full, .expanded])
        XCTAssertEqual(
            TranscriptDensitySettings.allLevels.map(TranscriptDensitySettings.key),
            ["compact", "in-progress", "default", "detailed"]
        )
        XCTAssertEqual(
            TranscriptDensitySettings.allLevels.map(TranscriptDensitySettings.label),
            ["Summary", "In progress", "Full", "Expanded"]
        )
        XCTAssertEqual(
            TranscriptDensitySettings.description(.summary),
            "Each turn's work folds into one summary line."
        )
        XCTAssertEqual(
            TranscriptDensitySettings.description(.inProgress),
            "Groups stay closed, and a trailing group shows its live or last tool."
        )
        XCTAssertEqual(
            TranscriptDensitySettings.description(.full),
            "Tools fold into groups, and the latest one stays open."
        )
        XCTAssertEqual(
            TranscriptDensitySettings.description(.expanded),
            "Every group opens, with thinking and tool output expanded."
        )
    }

    func testPersistenceRoundTripAndFallback() {
        let suite = "TranscriptDensityTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }

        XCTAssertEqual(TranscriptDensitySettings.load(from: defaults), .full)

        let center = NotificationCenter()
        var notifications = 0
        let token = center.addObserver(forName: TranscriptDensitySettings.didChange, object: nil, queue: nil) { _ in
            notifications += 1
        }
        defer { center.removeObserver(token) }

        for level in TranscriptDensitySettings.allLevels {
            TranscriptDensitySettings.applyLocal(level, defaults: defaults, center: center)
            XCTAssertEqual(TranscriptDensitySettings.load(from: defaults), level)
        }
        XCTAssertEqual(notifications, TranscriptDensitySettings.allLevels.count)

        defaults.set("unknown-future-density", forKey: TranscriptDensitySettings.defaultsKey)
        XCTAssertEqual(TranscriptDensitySettings.load(from: defaults), .full)
        XCTAssertNil(TranscriptDensitySettings.fromKey("Compact"))
        XCTAssertEqual(TranscriptDensitySettings.fromKey("  in-progress  "), .inProgress)
    }

    func testSyncReconciliationRulesMatchDesktop() {
        // Remote differs from local -> apply locally without echoing back.
        XCTAssertEqual(
            TranscriptDensitySettings.syncAction(remote: .summary, local: .full, synced: false, alreadySeeded: false),
            .apply(.summary)
        )
        XCTAssertEqual(
            TranscriptDensitySettings.syncAction(remote: .expanded, local: .inProgress, synced: true, alreadySeeded: true),
            .apply(.expanded)
        )

        // Remote matches local -> no-op (echo of own write).
        XCTAssertEqual(
            TranscriptDensitySettings.syncAction(remote: .inProgress, local: .inProgress, synced: true, alreadySeeded: false),
            .none
        )

        // Remote missing: seed once only when workspace is synced and local != .full.
        XCTAssertEqual(
            TranscriptDensitySettings.syncAction(remote: nil, local: .summary, synced: false, alreadySeeded: false),
            .none
        )
        XCTAssertEqual(
            TranscriptDensitySettings.syncAction(remote: nil, local: .summary, synced: true, alreadySeeded: false),
            .seed(.summary)
        )
        XCTAssertEqual(
            TranscriptDensitySettings.syncAction(remote: nil, local: .summary, synced: true, alreadySeeded: true),
            .none
        )
        XCTAssertEqual(
            TranscriptDensitySettings.syncAction(remote: nil, local: .full, synced: true, alreadySeeded: false),
            .none
        )
    }

    @MainActor
    func testSettingsViewControllerSelectionAndLiveUpdates() {
        let app = AppModel()
        let vc = TranscriptDensitySettingsViewController(app: app)
        vc.loadViewIfNeeded()

        XCTAssertEqual(vc.title, "Tool Calls & Thinking")
        XCTAssertEqual(vc.displayedSelection, .full)

        // Select "In progress" (index 1).
        vc.collectionView(vc.collectionView, didSelectItemAt: IndexPath(item: 1, section: 0))
        XCTAssertEqual(app.transcriptDensity, .inProgress)
        XCTAssertEqual(TranscriptDensitySettings.current, .inProgress)
        XCTAssertEqual(vc.displayedSelection, .inProgress)

        // Select "Expanded" (index 3).
        vc.collectionView(vc.collectionView, didSelectItemAt: IndexPath(item: 3, section: 0))
        XCTAssertEqual(app.transcriptDensity, .expanded)
        XCTAssertEqual(vc.displayedSelection, .expanded)

        // External update on AppModel (as from desktop sync) updates the checkmark live.
        app.setTranscriptDensity(.summary)
        XCTAssertEqual(vc.displayedSelection, .summary)
    }
}
