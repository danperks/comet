// The desktop's Git surfaces (the right pane's Diffs and History) on the
// phone: a Git submenu in the session's ⋯ menu and a Git row in its deck
// open a sheet on the chat's checkout, with Diffs and History side by side.
// Offered only once the chat's row shows a branch, as the desktop offers
// them only where the project has Git.

import UIKit

@MainActor
enum GitEntry {
    enum Tab: Int { case diffs, history }

    /// The chat's checkout when it is a Git repository on a reachable host.
    private static func client(chatId: String, app: AppModel) -> GitClient? {
        guard !app.isDemo, let row = app.row(chatId), row.branch?.isEmpty == false,
              let cwd = row.cwd, !cwd.isEmpty, let relay = app.hostRelay(forChat: chatId)
        else { return nil }
        return GitClient(relay: relay, chatId: chatId, cwd: cwd)
    }

    static func menuItems(_ controller: UIViewController, chatId: String, app: AppModel) -> [UIMenuElement] {
        guard client(chatId: chatId, app: app) != nil else { return [] }
        let open = { [weak controller, weak app] (tab: Tab) in
            guard let controller, let app else { return }
            present(from: controller, chatId: chatId, app: app, tab: tab)
        }
        let diffs = UIAction(title: "Diffs", image: UIImage(systemName: "plus.forwardslash.minus")) { _ in open(.diffs) }
        diffs.accessibilityIdentifier = "session-git-diffs"
        let history = UIAction(title: "History", image: UIImage(systemName: "clock.arrow.trianglehead.counterclockwise.rotate.90")) { _ in open(.history) }
        history.accessibilityIdentifier = "session-git-history"
        let menu = UIMenu(title: "Git", subtitle: app.row(chatId)?.branch, image: UIImage(systemName: "arrow.triangle.pull"), children: [diffs, history])
        return [menu]
    }

    static func present(from controller: UIViewController, chatId: String, app: AppModel, tab: Tab) {
        guard let client = client(chatId: chatId, app: app) else { return }
        var top = controller
        while let presented = top.presentedViewController, !presented.isBeingDismissed { top = presented }
        let row = app.row(chatId)
        let git = GitViewController(client: client, branch: row?.branch, tab: tab)
        let nav = UINavigationController(rootViewController: git)
        nav.modalPresentationStyle = .pageSheet
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.medium(), .large()]
            sheet.selectedDetentIdentifier = .large
            sheet.prefersGrabberVisible = true
            sheet.prefersEdgeAttachedInCompactHeight = true
        }
        top.view.endEditing(true)
        top.present(nav, animated: true)
    }
}

/// Diffs and History behind one segmented control, like the desktop's two
/// right-pane surfaces. Each child sets its own bar buttons on this screen.
final class GitViewController: UIViewController {
    private let client: GitClient
    private let branch: String?
    private let picker = UISegmentedControl(items: ["Diffs", "History"])
    private lazy var diffs = GitDiffViewController(client: client, scope: .workingTree, currentBranch: branch)
    private lazy var history = GitHistoryViewController(client: client)
    private var current: GitEntry.Tab

    init(client: GitClient, branch: String?, tab: GitEntry.Tab) {
        self.client = client
        self.branch = branch
        self.current = tab
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.largeTitleDisplayMode = .never
        picker.selectedSegmentIndex = current.rawValue
        picker.accessibilityIdentifier = "git-tabs"
        picker.addAction(UIAction { [weak self] _ in
            guard let self, let tab = GitEntry.Tab(rawValue: self.picker.selectedSegmentIndex) else { return }
            self.show(tab)
        }, for: .valueChanged)
        navigationItem.titleView = picker
        navigationItem.leftBarButtonItem = UIBarButtonItem(systemItem: .close, primaryAction: UIAction { [weak self] _ in self?.dismiss(animated: true) })
        show(current)
    }

    private func show(_ tab: GitEntry.Tab) {
        current = tab
        let incoming: UIViewController = tab == .diffs ? diffs : history
        let outgoing: UIViewController = tab == .diffs ? history : diffs
        if outgoing.parent == self {
            outgoing.willMove(toParent: nil)
            outgoing.view.removeFromSuperview()
            outgoing.removeFromParent()
        }
        guard incoming.parent != self else { return }
        addChild(incoming)
        incoming.view.frame = view.bounds
        incoming.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(incoming.view)
        incoming.didMove(toParent: self)
        (incoming as? GitChromeProviding)?.applyChrome(to: navigationItem)
        setContentScrollView((incoming as? GitChromeProviding)?.contentScrollView, for: .top)
    }

    func chromeChanged(_ child: UIViewController) {
        guard child.parent == self else { return }
        (child as? GitChromeProviding)?.applyChrome(to: navigationItem)
    }
}

/// A Git screen that can live in the tabbed sheet or pushed on its own.
@MainActor
protocol GitChromeProviding: AnyObject {
    var contentScrollView: UIScrollView? { get }
    func applyChrome(to item: UINavigationItem)
}

extension GitChromeProviding where Self: UIViewController {
    /// The navigation item this screen's buttons belong on.
    func refreshChrome() {
        if let container = parent as? GitViewController {
            container.chromeChanged(self)
        } else {
            applyChrome(to: navigationItem)
        }
    }
}

enum GitTime {
    private static let iso: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()
    private static let isoFractional: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()
    private static let relative: RelativeDateTimeFormatter = {
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .abbreviated
        return f
    }()

    static func date(_ text: String) -> Date? {
        iso.date(from: text) ?? isoFractional.date(from: text)
    }

    static func ago(_ text: String, now: Date = Date()) -> String? {
        guard let date = date(text) else { return nil }
        if now.timeIntervalSince(date) < 60 { return "now" }
        return relative.localizedString(for: date, relativeTo: now)
    }
}
