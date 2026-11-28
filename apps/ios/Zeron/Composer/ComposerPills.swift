// The desktop's composer pill row (crates/ui/src/composer_pills.rs) on the
// phone, and the one place pills live. The session's status pill stays
// pinned at the leading edge and the companions (subagents, side chats,
// terminals) at the trailing edge, so both stay on screen. Everything
// between them — the connection, the written plan, the checklist, the
// queued messages, the pull request, a Slack thread — scrolls sideways.
// The queue tray is the session's own; folding it is the pill's job.

import SafariServices
import UIKit

@MainActor
final class ComposerPills {
    private weak var controller: UIViewController?
    private weak var composer: ComposerBar?
    private weak var app: AppModel?
    private let chatId: String
    private let tracker: PillsTracker
    private let planTracker: PlanTracker?
    private var tokens: [AnyObject] = []
    private var row: PillRow?
    private var tray: TodoTray?
    private var queueView: QueuePanel?
    /// `nil` follows the rule: open while work remains, compact once done.
    private var todosExpanded: Bool?
    private var wasSettled = false
    private var dismissedSignature: String?

    static func attach(_ controller: UIViewController, chatId: String, app: AppModel, composer: ComposerBar) {
        guard let tracker = app.client?.pillsTracker(chatId: chatId) else { return }
        let pills = ComposerPills(controller, chatId: chatId, app: app, composer: composer, tracker: tracker)
        ZeronSessionHooks.keep(pills, aliveWith: controller)
    }

    private init(_ controller: UIViewController, chatId: String, app: AppModel, composer: ComposerBar, tracker: PillsTracker) {
        self.controller = controller
        self.chatId = chatId
        self.app = app
        self.composer = composer
        self.tracker = tracker
        self.planTracker = app.client?.planTracker(chatId: chatId)
        tokens.append(app.observeSession(chatId) { [weak self] in self?.refresh() })
        tokens.append(app.observe { [weak self] in self?.refresh() })
        tokens.append(app.terminals.observe { [weak self] chat in
            guard chat == self?.chatId else { return }
            self?.refresh()
        })
        DispatchQueue.main.async { [weak self] in self?.refresh() }
    }

    private func refresh() {
        guard let installed = row ?? install() else { return }
        let snapshot = tracker.view()
        resolveSlack(snapshot.slack)
        let signature = snapshot.todos.map { $0.items.map { "\($0.status):\($0.text)" }.joined(separator: "\n") }
        if signature != dismissedSignature, dismissedSignature != nil, signature != nil {
            dismissedSignature = nil
        }
        let showTodos = snapshot.todos.flatMap { dismissedSignature == signature ? nil : $0 }
        if let todos = showTodos {
            let settled = todos.finished && !snapshot.turnRunning
            if settled && !wasSettled { todosExpanded = nil }
            wasSettled = settled
        }
        let expanded = showTodos.map { todosExpanded ?? !$0.finished } ?? false
        let session = app?.client?.session(chatId: chatId)
        let composerState = session?.composer()
        installed.set(
            snapshot,
            connection: ConnectionStatus.of(
                connectivity: app?.connectivity,
                room: composerState?.room,
                host: composerState?.host,
                deliveryDegraded: composerState?.deliveryDegraded ?? false,
                isCloud: app?.row(chatId)?.isCloud ?? false
            ),
            plan: planTracker?.view(),
            todos: showTodos,
            todosOpen: expanded,
            queueOpen: !ZeronSessionHooks.queueFolded(chatId),
            companions: app.map { CompanionStrip.State.current(app: $0, chatId: chatId) } ?? CompanionStrip.State()
        )
        tray?.set(showTodos, open: expanded)
        applyQueue(snapshot.queueCount)
        let hidden = installed.isEmpty
        guard installed.isHidden != hidden else { return }
        UIView.animate(withDuration: 0.25, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction]) {
            installed.isHidden = hidden
            installed.alpha = hidden ? 0 : 1
            installed.superview?.layoutIfNeeded()
        }
    }

    /// Ask the chat's host to name each Slack thread's channel; a pill that
    /// gets one redraws. The tracker asks once per thread.
    private func resolveSlack(_ threads: [SlackPill]) {
        for thread in threads where thread.pending {
            let tracker = tracker
            let url = thread.url
            Task { [weak self] in
                if await tracker.resolveSlack(url: url) { self?.refresh() }
            }
        }
    }

    private func install() -> PillRow? {
        guard let composer, let stack = composer.superview as? UIStackView,
              let queue = stack.arrangedSubviews.first(where: { $0 is QueuePanel }) as? QueuePanel else { return nil }
        let row = PillRow()
        row.isHidden = true
        row.alpha = 0
        // The working banner was its own row. It leads this bar now, fixed.
        // Pull it out before reading the queue's index: removing the row
        // shifts everything above the queue up by one.
        if let statusRow = stack.arrangedSubviews.first(where: { view in
            (view as? UIStackView)?.arrangedSubviews.contains { $0 is StatusPill } == true
        }) {
            if let status = (statusRow as? UIStackView)?.arrangedSubviews.first(where: { $0 is StatusPill }) as? StatusPill {
                statusRow.removeFromSuperview()
                row.pin(status)
            }
        }
        let index = stack.arrangedSubviews.firstIndex(of: queue) ?? stack.arrangedSubviews.endIndex
        row.onPlan = { [weak self] in self?.openPlan() }
        row.onReconnect = { [weak self] in
            guard let self else { return }
            try? self.app?.client?.session(chatId: self.chatId)?.retryDelivery()
        }
        row.onTodos = { [weak self] in self?.toggleTodos() }
        row.onQueue = { [weak self] in self?.toggleQueue() }
        row.onOpen = { [weak self] url in
            self?.openLinked(url)
        }
        row.onCompanions = { [weak self] section in
            (self?.controller as? SessionViewController)?.showCompanions(section: section)
        }
        row.onShowList = { [weak self] title, rows in
            guard let controller = self?.controller else { return }
            let list = CountListController(title: title, rows: rows) { row in row.open() }
            let nav = UINavigationController(rootViewController: list)
            nav.modalPresentationStyle = .pageSheet
            if let sheet = nav.sheetPresentationController {
                sheet.detents = [.medium(), .large()]
                sheet.prefersGrabberVisible = true
            }
            controller.present(nav, animated: true)
        }
        let tray = TodoTray()
        tray.isHidden = true
        tray.onHide = { [weak self] in self?.dismissTodos() }
        stack.insertArrangedSubview(row, at: index)
        stack.insertArrangedSubview(tray, at: index + 1)
        self.row = row
        self.tray = tray
        self.queueView = queue
        return row
    }

    private func openPlan() {
        guard let controller, let app, let planTracker else { return }
        UISelectionFeedbackGenerator().selectionChanged()
        PlanViewController.present(from: controller, tracker: planTracker, chatId: chatId, app: app)
    }

    private func toggleTodos() {
        guard let todos = tracker.view().todos else { return }
        UISelectionFeedbackGenerator().selectionChanged()
        dismissedSignature = nil
        todosExpanded = !(todosExpanded ?? !todos.finished)
        refresh()
    }

    private func dismissTodos() {
        guard let todos = tracker.view().todos else { return }
        dismissedSignature = todos.items.map { "\($0.status):\($0.text)" }.joined(separator: "\n")
        refresh()
    }

    private var editingQueue: Bool { composer?.placeholder == "Edit queued message" }

    private func toggleQueue() {
        // The row being edited has to stay on screen.
        if editingQueue { return }
        UISelectionFeedbackGenerator().selectionChanged()
        ZeronSessionHooks.setQueueFolded(chatId, !ZeronSessionHooks.queueFolded(chatId))
        refresh()
    }

    /// Slack permalinks hand off to the Slack app. A pull-request URL opens in the system.
    private func openLinked(_ raw: String) {
        guard let url = URL(string: raw), let controller else { return }
        switch SlackPermalink.handoff(for: url) {
        case .slackApp:
            UIApplication.shared.open(url, options: [.universalLinksOnly: true]) { opened in
                guard !opened else { return }
                DispatchQueue.main.async {
                    let safari = SFSafariViewController(url: url)
                    safari.preferredControlTintColor = Palette.accent
                    controller.present(safari, animated: true)
                }
            }
        case .inAppBrowser:
            let safari = SFSafariViewController(url: url)
            safari.preferredControlTintColor = Palette.accent
            controller.present(safari, animated: true)
        case .system:
            UIApplication.shared.open(url)
        }
    }

    private func applyQueue(_ count: UInt32) {
        guard composer?.isHidden == false, !editingQueue else { return }
        queueView?.isHidden = count == 0 || ZeronSessionHooks.queueFolded(chatId)
    }
}

/// The row itself. The status pill and the companion indicator stay pinned
/// at the two ends. The pills between them live in a horizontal scroller,
/// so a long plan title never pushes either end off screen.
final class PillRow: UIView {
    /// Slack's four-colour mark at the PR icon's 12pt; the vector asset is
    /// 24pt. Original rendering, so the pill's tint leaves it alone.
    private static let slackMark: UIImage? = UIImage(named: "slack-mark").map { mark in
        let side: CGFloat = 12
        return UIGraphicsImageRenderer(size: CGSize(width: side, height: side)).image { _ in
            mark.draw(in: CGRect(x: 0, y: 0, width: side, height: side))
        }.withRenderingMode(.alwaysOriginal)
    }

    var onReconnect: (() -> Void)? {
        get { connection.onReconnect }
        set { connection.onReconnect = newValue }
    }
    var onPlan: (() -> Void)?
    var onTodos: (() -> Void)?
    var onQueue: (() -> Void)?
    var onOpen: ((String) -> Void)?
    /// Presents the count pill's list. Tests inject this; the session uses a sheet.
    var onShowList: ((String, [CountListRow]) -> Void)?
    var onCompanions: ((CompanionsViewController.Section) -> Void)? {
        get { companions.onTap }
        set { companions.onTap = newValue }
    }
    /// The scrolling middle. The pinned ends are not in here.
    private let stack = UIStackView()
    private let bar = UIStackView()
    /// Kept for the row's life so a refresh never closes its open menu.
    private let connection = ConnectionPill()
    /// Subagents, side chats and terminals. Pinned, hidden when there's none.
    private let companions = CompanionStrip()
    /// Slack and pull-request counts sit with the companions, trailing.
    private let slackChip = CompanionChip()
    private let pullChip = CompanionChip()
    private var ageTimer: Timer?
    private var lastSnapshot: PillSnapshot?
    /// The session's working banner, once the session screen has handed it over.
    private weak var status: StatusPill?
    private(set) var isEmpty = true

    override init(frame: CGRect) {
        super.init(frame: frame)
        bar.axis = .horizontal
        bar.spacing = 6
        bar.alignment = .center
        bar.translatesAutoresizingMaskIntoConstraints = false
        addSubview(bar)

        let scroll = UIScrollView()
        scroll.showsHorizontalScrollIndicator = false
        scroll.alwaysBounceHorizontal = false
        scroll.clipsToBounds = true
        scroll.delaysContentTouches = false
        // The ends keep their width; only this middle gives way, and it
        // scrolls once the pills no longer fit between them.
        scroll.setContentHuggingPriority(.defaultLow, for: .horizontal)
        scroll.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        stack.axis = .horizontal
        stack.spacing = 6
        stack.alignment = .center
        stack.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)

        connection.isHidden = true
        stack.addArrangedSubview(connection)
        companions.isHidden = true
        companions.setContentHuggingPriority(.required, for: .horizontal)
        companions.setContentCompressionResistancePriority(.required, for: .horizontal)
        slackChip.isHidden = true
        pullChip.isHidden = true
        slackChip.accessibilityIdentifier = "pill-slack"
        pullChip.accessibilityIdentifier = "pill-pull-requests"
        bar.addArrangedSubview(scroll)
        bar.addArrangedSubview(companions)
        bar.addArrangedSubview(slackChip)
        bar.addArrangedSubview(pullChip)
        NSLayoutConstraint.activate([
            bar.topAnchor.constraint(equalTo: topAnchor),
            bar.leadingAnchor.constraint(equalTo: leadingAnchor),
            bar.trailingAnchor.constraint(equalTo: trailingAnchor),
            bar.bottomAnchor.constraint(equalTo: bottomAnchor),
            scroll.heightAnchor.constraint(equalToConstant: 32),
            stack.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            stack.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor),
            stack.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            stack.heightAnchor.constraint(equalTo: scroll.frameLayoutGuide.heightAnchor),
        ])
    }

    /// The working banner leads the bar and does not scroll.
    func pin(_ pill: StatusPill) {
        status = pill
        // Stay as wide as the words, and yield to the companion indicator
        // before truncating, never the other way.
        pill.setContentHuggingPriority(.required, for: .horizontal)
        pill.setContentCompressionResistancePriority(.defaultHigh, for: .horizontal)
        bar.insertArrangedSubview(pill, at: 0)
    }

    /// Whether anything in the bar is showing. The session screen calls this
    /// when the banner shows or hides on its own; the pill refresh reads it.
    func syncChrome() {
        let middle = stack.arrangedSubviews.contains { !$0.isHidden }
        isEmpty = !(status?.isHidden == false || !companions.isHidden || middle)
    }

    required init?(coder: NSCoder) { fatalError() }

    /// The plan pill's title, or `nil` when it would repeat the todos pill: a
    /// plan pill needs a written plan, and leaves the step count to the
    /// checklist's pill whenever that one shows.
    static func planTitle(_ plan: PlanView, todosShown: Bool) -> String? {
        guard plan.markdown != nil else { return nil }
        let base = todosShown ? "Plan" : plan.title
        return plan.canBuild ? "\(base) · Ready to build" : base
    }

    func set(_ snapshot: PillSnapshot, connection status: ConnectionStatus?, plan: PlanView?, todos: TodoPill?, todosOpen: Bool, queueOpen: Bool, companions: CompanionStrip.State) {
        stack.arrangedSubviews.filter { $0 !== connection }.forEach { $0.removeFromSuperview() }
        if let status { connection.set(status) }
        connection.isHidden = status == nil
        self.companions.apply(companions)
        self.companions.isHidden = companions.isEmpty
        if let plan, let title = Self.planTitle(plan, todosShown: todos != nil) {
            let button = pill(
                title: title,
                symbol: "doc.text",
                tint: plan.canBuild ? Palette.accent : Palette.tertiary,
                open: plan.canBuild,
                chevron: false,
                label: plan.canBuild ? "Plan, ready to build" : "Open plan",
                action: { [weak self] in self?.onPlan?() }
            )
            button.accessibilityIdentifier = "pill-plan"
            stack.addArrangedSubview(button)
        }
        if let todos {
            stack.addArrangedSubview(pill(
                title: todos.label,
                symbol: todos.finished ? "checkmark" : "checklist",
                tint: todos.finished ? Palette.success : Palette.tertiary,
                open: todosOpen,
                label: todosOpen ? "Collapse todo list" : "Expand todo list",
                action: { [weak self] in self?.onTodos?() }
            ))
        }
        if snapshot.queueCount > 0 {
            stack.addArrangedSubview(pill(
                title: "\(snapshot.queueCount) queued",
                symbol: "list.bullet",
                tint: Palette.tertiary,
                open: queueOpen,
                label: queueOpen ? "Collapse queued messages" : "Expand queued messages",
                action: { [weak self] in self?.onQueue?() }
            ))
        }
        lastSnapshot = snapshot
        applyCountChips(snapshot)
        syncChrome()
    }

    private func refreshAges() {
        guard let lastSnapshot else { return }
        applyCountChips(lastSnapshot)
    }

    /// Whether the 30 s age refresh is scheduled (tests).
    var ageRefreshScheduled: Bool { ageTimer != nil }

    /// The age timer runs only while a pill shows an age and the row is on
    /// screen: an idle session screen schedules nothing.
    private func syncAgeTimer() {
        let aged = !slackChip.isHidden || !pullChip.isHidden
        if aged, window != nil {
            guard ageTimer == nil else { return }
            ageTimer = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { [weak self] _ in
                self?.refreshAges()
            }
            ageTimer?.tolerance = 5
        } else {
            ageTimer?.invalidate()
            ageTimer = nil
        }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        syncAgeTimer()
    }

    /// Companions, then Slack, then pull requests, in the trailing group.
    private func applyCountChips(_ snapshot: PillSnapshot) {
        let now = Int64(Date().timeIntervalSince1970 * 1000)
        let threads = snapshot.slack
        slackChip.isHidden = threads.isEmpty
        if !threads.isEmpty {
            let posted = PostedAge.newest(threads.map(\.postedAtMs))
            let rows = ComposerCountPills.slackRows(threads, nowMs: now) { [weak self] url in self?.onOpen?(url) }
            slackChip.removeTarget(nil, action: nil, for: .touchUpInside)
            slackChip.addAction(UIAction { [weak self] _ in self?.onShowList?("Slack threads", rows) }, for: .touchUpInside)
            slackChip.configure(
                glyph: nil,
                symbol: nil,
                text: ComposerCountPills.pillText(count: threads.count, postedAtMs: posted, nowMs: now),
                label: ComposerCountPills.slackLabel(threads.count)
            )
            slackChip.setIconImage(Self.slackMark)
        }
        let prs = snapshot.pullRequest.map { [$0] } ?? []
        pullChip.isHidden = prs.isEmpty
        if !prs.isEmpty {
            let posted = PostedAge.newest(prs.map(\.postedAtMs))
            let rows = ComposerCountPills.pullRequestRows(prs, nowMs: now) { [weak self] url in self?.onOpen?(url) }
            pullChip.removeTarget(nil, action: nil, for: .touchUpInside)
            pullChip.addAction(UIAction { [weak self] _ in self?.onShowList?("Pull requests", rows) }, for: .touchUpInside)
            pullChip.configure(
                glyph: nil,
                symbol: "arrow.triangle.pull",
                text: ComposerCountPills.pillText(count: prs.count, postedAtMs: posted, nowMs: now),
                label: ComposerCountPills.pullRequestLabel(prs.count)
            )
        }
        syncAgeTimer()
    }

    private func pill(title: String, symbol: String? = nil, image: UIImage? = nil, tint: UIColor, open: Bool, chevron: Bool = true, label: String, action: @escaping () -> Void) -> UIButton {
        var config = UIButton.Configuration.glass()
        config.image = image ?? symbol.flatMap {
            UIImage(systemName: $0, withConfiguration: UIImage.SymbolConfiguration(pointSize: 11, weight: .medium))
        }
        config.imagePadding = 6
        config.baseForegroundColor = open ? Palette.text : Palette.secondary
        config.cornerStyle = .capsule
        config.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 12)
        let titleText = NSMutableAttributedString(string: title, attributes: [
            .font: Fonts.ui(open ? .sansMedium : .sans, 12),
            .foregroundColor: open ? Palette.text : Palette.secondary,
        ])
        if chevron {
            titleText.append(NSAttributedString(string: open ? "  ⌄" : "  ›", attributes: [
                .font: Fonts.ui(.sans, 12),
                .foregroundColor: Palette.tertiary,
            ]))
        }
        config.attributedTitle = AttributedString(titleText)
        config.imageColorTransformer = UIConfigurationColorTransformer { _ in tint }
        let button = UIButton(configuration: config, primaryAction: UIAction { _ in action() })
        button.accessibilityLabel = label
        button.setContentCompressionResistancePriority(.required, for: .horizontal)
        return button
    }
}

/// The checklist under its pill. Hidden while the pill is compact.
final class TodoTray: UIView {
    var onHide: (() -> Void)?
    private let glass = Glass.surface(radius: 16)
    private let stack = UIStackView()

    override init(frame: CGRect) {
        super.init(frame: frame)
        glass.translatesAutoresizingMaskIntoConstraints = false
        addSubview(glass)
        stack.axis = .vertical
        stack.spacing = 8
        stack.translatesAutoresizingMaskIntoConstraints = false
        glass.contentView.addSubview(stack)
        NSLayoutConstraint.activate([
            glass.topAnchor.constraint(equalTo: topAnchor),
            glass.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            glass.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            glass.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.topAnchor.constraint(equalTo: glass.contentView.topAnchor, constant: 10),
            stack.leadingAnchor.constraint(equalTo: glass.contentView.leadingAnchor, constant: 12),
            stack.trailingAnchor.constraint(equalTo: glass.contentView.trailingAnchor, constant: -12),
            stack.bottomAnchor.constraint(equalTo: glass.contentView.bottomAnchor, constant: -10),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    func set(_ todos: TodoPill?, open: Bool) {
        let show = open && todos != nil
        isHidden = !show
        guard let todos, show else { return }
        stack.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for item in todos.items {
            let (symbol, tint): (String, UIColor) = switch item.status {
            case .completed: ("checkmark.circle.fill", Palette.success)
            case .inProgress: ("circle.dotted", Palette.accent)
            case .pending: ("circle", Palette.tertiary)
            }
            let row = UIStackView()
            row.axis = .horizontal
            row.spacing = 8
            row.alignment = .firstBaseline
            let icon = UIImageView(image: UIImage(systemName: symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 12, weight: .medium)))
            icon.tintColor = tint
            icon.setContentHuggingPriority(.required, for: .horizontal)
            let label = UILabel()
            label.text = item.text
            label.font = Fonts.ui(.sans, 13)
            label.textColor = item.status == .completed ? Palette.secondary : Palette.text
            label.numberOfLines = 0
            row.addArrangedSubview(icon)
            row.addArrangedSubview(label)
            stack.addArrangedSubview(row)
        }
        var hide = UIButton.Configuration.plain()
        hide.title = "Hide checklist"
        hide.baseForegroundColor = Palette.tertiary
        hide.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { incoming in
            var next = incoming
            next.font = Fonts.ui(.sans, 12)
            return next
        }
        let button = UIButton(configuration: hide, primaryAction: UIAction { [weak self] _ in self?.onHide?() })
        button.contentHorizontalAlignment = .leading
        stack.addArrangedSubview(button)
    }
}
