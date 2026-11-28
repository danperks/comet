import UIKit

/// Navigation entry points the scene and screens use without knowing which
/// shell is on screen (iPhone tabs or the iPad split).
protocol AppRouter: AnyObject {
    func openSession(_ chatId: String)
    func presentNewSession(prompt: String?)
    func showSettings()
    func showSearch()
}

/// The app's shell: Zeron mobile with a sidebar. The sidebar is the phone's
/// Sessions page (same rows, sections, wallpaper) over a bottom toolbar;
/// the main column shows the open session or the phone's new-session page.
/// It shows when the window is regular in both directions (iPad, an unfolded
/// iPhone Duo); anything else (iPhone, the Duo folded, Slide Over, narrow
/// Split View) collapses to the iPhone tab shell.
final class SplitRootController: UISplitViewController, UISplitViewControllerDelegate, UINavigationControllerDelegate, AppRouter {
    private let app: AppModel
    private let sidebar: SidebarViewController
    private let detail = UINavigationController()
    /// The open session's companions (agents, side chats, terminals) beside
    /// it: the inspector column.
    private let inspector = UINavigationController()
    private var inspectorChatId: String?
    /// The sidebar's mode before the inspector made room for itself.
    private var modeBeforeInspector: UISplitViewController.DisplayMode?
    private lazy var tabs = MainTabController(app: app)
    private(set) var currentChatId: String?
    private var edgePan: UIPanGestureRecognizer?
    private var sidebarPan: UIPanGestureRecognizer?
    private var edgeClaim: DuoPaneEdge?

    init(app: AppModel) {
        self.app = app
        self.sidebar = SidebarViewController(app: app)
        super.init(style: .doubleColumn)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        delegate = self
        preferredDisplayMode = .oneBesideSecondary
        preferredSplitBehavior = .tile
        // About a phone's width, so the rows read as they do on iPhone.
        preferredPrimaryColumnWidth = 360
        minimumPrimaryColumnWidth = 320
        maximumPrimaryColumnWidth = 400
        primaryBackgroundStyle = .none
        // Our own toggles instead of the system's: the sidebar's is in its
        // header (the split's bar above it is hidden), and while it's hidden
        // the main column offers it back beside New Session. ⌘B also works.
        displayModeButtonVisibility = .never
        setViewController(sidebar, for: .primary)
        detail.navigationBar.titleTextAttributes = [.font: Fonts.ui(.sansSemibold, 17), .foregroundColor: Palette.text]
        detail.navigationBar.tintColor = Palette.text
        detail.delegate = self
        setViewController(detail, for: .secondary)
        inspector.navigationBar.titleTextAttributes = [.font: Fonts.ui(.sansSemibold, 17), .foregroundColor: Palette.text]
        inspector.navigationBar.tintColor = Palette.text
        inspector.view.backgroundColor = Palette.background
        preferredInspectorColumnWidth = 400
        minimumInspectorColumnWidth = 340
        maximumInspectorColumnWidth = 480
        setViewController(inspector, for: .inspector)
        hide(.inspector)
        setViewController(tabs, for: .compact)
        // The system column swipe only moves the sidebar, and it fights the
        // chat's own edge pans. Those pans own both columns.
        presentsWithGesture = false
        let edgePan = UIPanGestureRecognizer(target: self, action: #selector(chatEdgePanned(_:)))
        edgePan.delegate = self
        edgePan.maximumNumberOfTouches = 1
        detail.view.addGestureRecognizer(edgePan)
        self.edgePan = edgePan
        let sidebarPan = UIPanGestureRecognizer(target: self, action: #selector(sidebarPanned(_:)))
        sidebarPan.delegate = self
        sidebar.view.addGestureRecognizer(sidebarPan)
        self.sidebarPan = sidebarPan
        // A phone in landscape is compact in height but can be regular in
        // width (the larger models); it keeps the tab shell. The split
        // collapses on its own horizontal class, so pin that to compact.
        registerForTraitChanges([UITraitVerticalSizeClass.self]) { (self: SplitRootController, _) in
            self.syncCollapse()
        }
        syncCollapse()
    }

    private func syncCollapse() {
        if traitCollection.verticalSizeClass == .compact {
            traitOverrides.horizontalSizeClass = .compact
        } else if traitOverrides.contains(UITraitHorizontalSizeClass.self) {
            traitOverrides.remove(UITraitHorizontalSizeClass.self)
        }
    }

    /// The main column starts on the new-session page, built only once the
    /// sidebar is actually on screen (an iPhone may never expand).
    override func viewIsAppearing(_ animated: Bool) {
        super.viewIsAppearing(animated)
        if !isCollapsed, detail.viewControllers.isEmpty { showDraft(prompt: nil, focus: false) }
    }

    /// Narrow windows hold the sidebar at its minimum (an iPad mini in
    /// portrait gets 320). The unfolded iPhone Duo is narrower still (669pt
    /// in portrait): it goes lower so the session column keeps a phone's
    /// width for the transcript and composer.
    override func viewWillLayoutSubviews() {
        super.viewWillLayoutSubviews()
        let minimum: CGFloat = view.bounds.width < 700 ? 280 : 320
        if minimumPrimaryColumnWidth != minimum { minimumPrimaryColumnWidth = minimum }
    }

    override var keyCommands: [UIKeyCommand]? {
        [
            UIKeyCommand(title: "New Session", action: #selector(newSessionCommand), input: "n", modifierFlags: .command),
            UIKeyCommand(title: "Search", action: #selector(searchCommand), input: "f", modifierFlags: [.command, .shift]),
            UIKeyCommand(title: "Toggle Sidebar", action: #selector(toggleSidebarCommand), input: "b", modifierFlags: .command),
        ]
    }

    @objc private func newSessionCommand() { presentNewSession(prompt: nil) }
    @objc private func searchCommand() { showSearch() }
    @objc private func toggleSidebarCommand() {
        applyPane(currentPane() == .sessions ? .none : .sessions)
    }

    /// Sessions when the primary column is beside the chat, the chat pane
    /// when the inspector is showing, otherwise neither.
    func currentPane() -> DuoPane {
        if isShowing(.inspector) { return .chatPane }
        if displayMode == .secondaryOnly { return .none }
        return .sessions
    }

    func applyPane(_ pane: DuoPane) {
        guard !isCollapsed else { return }
        switch pane {
        case .sessions:
            if inspectorShown { hideCompanions() }
            UIView.animate(withDuration: 0.3) {
                self.preferredDisplayMode = .oneBesideSecondary
            }
            show(.primary)
        case .none:
            // Restoring the sidebar is hideCompanions' job; here both stay shut.
            modeBeforeInspector = inspectorShown ? .secondaryOnly : modeBeforeInspector
            if inspectorShown { hideCompanions() }
            UIView.animate(withDuration: 0.3) {
                self.preferredDisplayMode = .secondaryOnly
            }
        case .chatPane:
            guard let chatId = currentChatId else { return }
            let root = companionsRoot(for: chatId)
            if inspector.viewControllers.first !== root {
                inspector.setViewControllers([root], animated: false)
            }
            // Same rule as the companions button: under 1100pt the sidebar
            // steps aside, so the Duo never shows both columns.
            revealInspector()
        }
    }

    @objc private func sidebarPanned(_ pan: UIPanGestureRecognizer) {
        guard pan.state == .ended, currentPane() == .sessions else { return }
        let dx = pan.translation(in: pan.view).x
        if dx <= -48 { applyPane(.none) }
    }

    @objc private func chatEdgePanned(_ pan: UIPanGestureRecognizer) {
        switch pan.state {
        case .began:
            edgeClaim = claimedEdge(pan)
        case .ended:
            defer { edgeClaim = nil }
            guard let edge = edgeClaim ?? claimedEdge(pan) else { return }
            let dx = pan.translation(in: pan.view).x
            let machine = DuoPaneMachine(pane: currentPane())
            if let next = DuoPaneGesture.resolve(machine: machine, edge: edge, horizontal: dx) {
                applyPane(next)
            }
        case .cancelled, .failed:
            edgeClaim = nil
        default:
            break
        }
    }

    /// The chat column as it is drawn. The secondary controller's view can be wider than the column, so clip it to what the sessions column and the inspector do not cover.
    private func chatColumnFrameInWindow() -> CGRect {
        guard let window = view.window else { return .zero }
        var frame = detail.view.convert(detail.view.bounds, to: window)
        if !isCollapsed, displayMode != .secondaryOnly, sidebar.view.window != nil {
            let side = sidebar.view.convert(sidebar.view.bounds, to: window)
            let start = max(frame.minX, side.maxX)
            frame.size.width = max(0, frame.maxX - start)
            frame.origin.x = start
        }
        if isShowing(.inspector), inspector.view.window != nil {
            let inspectorFrame = inspector.view.convert(inspector.view.bounds, to: window)
            frame.size.width = max(0, min(frame.maxX, inspectorFrame.minX) - frame.minX)
        }
        return frame
    }

    /// A pan that starts in the chat column's left or right third.
    private func claimedEdge(_ pan: UIPanGestureRecognizer) -> DuoPaneEdge? {
        guard let host = pan.view, let window = host.window else { return nil }
        let column = chatColumnFrameInWindow()
        let point = host.convert(pan.location(in: host), to: window)
        guard DuoPaneGesture.accepts(point: point, chatColumn: column) else { return nil }
        let localX = point.x - column.minX
        return DuoPaneGesture.zone(x: localX, width: column.width)
    }

    /// The sidebar in or out, by the user's hand (its header button, the
    /// main column's, ⌘B). Their choice outlasts the companions panel's
    /// stepping it aside.
    func setSidebarShown(_ shown: Bool) {
        modeBeforeInspector = nil
        UIView.animate(withDuration: 0.3) {
            self.preferredDisplayMode = shown ? .oneBesideSecondary : .secondaryOnly
        }
    }

    // MARK: Main column chrome

    /// With the sidebar hidden the main column carries what it would have
    /// offered: a button to bring it back, and New Session (but not on the
    /// new-session page itself).
    private func syncDetailChrome(mode: UISplitViewController.DisplayMode? = nil, animated: Bool = false) {
        guard let root = detail.viewControllers.first else { return }
        let hidden = !isCollapsed && (mode ?? displayMode) == .secondaryOnly
        var items: [UIBarButtonItem] = []
        if hidden {
            let show = UIBarButtonItem(image: UIImage(systemName: "sidebar.left"), primaryAction: UIAction { [weak self] _ in
                self?.setSidebarShown(true)
            })
            show.accessibilityLabel = "Show Sidebar"
            show.accessibilityIdentifier = "sidebar-show"
            show.menuRepresentation = UIAction(title: "Show Sidebar", image: UIImage(systemName: "sidebar.left")) { [weak self] _ in
                self?.setSidebarShown(true)
            }
            items.append(show)
            if !(root is NewSessionViewController) {
                let compose = UIBarButtonItem(image: UIImage(systemName: "square.and.pencil"), primaryAction: UIAction { [weak self] _ in
                    self?.presentNewSession(prompt: nil)
                })
                compose.accessibilityLabel = "New session"
                compose.accessibilityIdentifier = "detail-new-session"
                compose.menuRepresentation = UIAction(title: "New Session", image: UIImage(systemName: "square.and.pencil")) { [weak self] _ in
                    self?.presentNewSession(prompt: nil)
                }
                items.append(compose)
            }
        }
        let current = root.navigationItem.leftBarButtonItems ?? []
        guard current.map(\.accessibilityIdentifier) != items.map(\.accessibilityIdentifier) else { return }
        root.navigationItem.leftItemsSupplementBackButton = true
        root.navigationItem.setLeftBarButtonItems(items.isEmpty ? nil : items, animated: animated)
    }

    func splitViewController(_ svc: UISplitViewController, willChangeTo displayMode: UISplitViewController.DisplayMode) {
        syncDetailChrome(mode: displayMode, animated: view.window != nil)
    }

    func splitViewControllerDidExpand(_ svc: UISplitViewController) {
        syncDetailChrome()
    }

    func navigationController(_ nav: UINavigationController, willShow vc: UIViewController, animated: Bool) {
        if nav === detail { syncDetailChrome() }
    }

    // MARK: AppRouter

    func openSession(_ chatId: String) {
        if presentedViewController != nil { dismiss(animated: true) }
        guard !isCollapsed else { return tabs.openSession(chatId) }
        if currentChatId == chatId, detail.viewControllers.first is SessionViewController { return }
        followInspector(to: chatId)
        guard let session = SessionViewController(app: app, chatId: chatId) else {
            return showSessionOpenError()
        }
        currentChatId = chatId
        sidebar.currentChatId = chatId
        detail.setViewControllers([session], animated: false)
    }

    private func showSessionOpenError() {
        if presentedViewController != nil { dismiss(animated: false) }
        view.endEditing(true)
        showDraft(prompt: nil, focus: false)
        sidebar.showSessions()
        show(.primary)
        Toast.show("Couldn't open session. Try again.", in: view.window)
    }

    func presentNewSession(prompt: String?) {
        presentSeededSession(prompt: prompt, seed: nil, isolated: false)
    }

    func presentSeededSession(prompt: String?, seed: NewSessionDraft?, isolated: Bool) {
        guard !isCollapsed else { return tabs.presentSeededSession(prompt: prompt, seed: seed, isolated: isolated) }
        showDraft(prompt: prompt, focus: true, seed: seed, isolated: isolated)
    }

    /// The new-session page in the main column. Launch shows it without the
    /// keyboard (it would cover half the column); asking for one focuses it.
    func showDraft(prompt: String?, focus: Bool, seed: NewSessionDraft? = nil, isolated: Bool = false) {
        currentChatId = nil
        sidebar.currentChatId = nil
        let draft = NewSessionViewController(app: app, prompt: prompt, embedded: true, seed: seed, isolated: isolated) { [weak self] chatId, handoff in
            guard let self, let handoff, let window = self.view.window, !self.isCollapsed else {
                self?.openSession(chatId)
                return
            }
            // In place: the chat replaces the draft in the column and the
            // handoff carries the composer and message across.
            guard let session = SessionViewController(app: self.app, chatId: chatId) else {
                return self.showSessionOpenError()
            }
            self.currentChatId = chatId
            self.sidebar.currentChatId = chatId
            UIView.performWithoutAnimation {
                self.detail.setViewControllers([session], animated: false)
                self.view.layoutIfNeeded()
                session.prepareArrival()
            }
            DraftHandoffAnimator.run(handoff, into: session, window: window)
        }
        draft.focusOnAppear = focus
        detail.setViewControllers([draft], animated: false)
    }

    func showSettings() {
        guard !isCollapsed else { return tabs.showSettings() }
        let nav = MainTabController.nav(MoreViewController(app: app))
        nav.modalPresentationStyle = .formSheet
        nav.topViewController?.navigationItem.rightBarButtonItem = UIBarButtonItem(systemItem: .done, primaryAction: UIAction { [weak nav] _ in
            nav?.dismiss(animated: true)
        })
        present(nav, animated: true)
    }

    func showSearch() {
        guard !isCollapsed else { return tabs.showSearch() }
        if displayMode == .secondaryOnly { show(.primary) }
        sidebar.focusSearch()
    }

    /// A session came on screen in either shell (sidebar, tabs, search):
    /// it's the one to keep across a width change.
    func sessionDidAppear(_ chatId: String) {
        currentChatId = chatId
        sidebar.currentChatId = chatId
        followInspector(to: chatId)
    }

    // MARK: Companions (the inspector)

    private var inspectorShown: Bool { isShowing(.inspector) }

    /// The companions panel for `chatId` beside it, or put away when it's
    /// already showing that panel.
    func toggleCompanions(for chatId: String, section: CompanionsViewController.Section?) {
        if inspectorShown, inspectorChatId == chatId, inspector.viewControllers.count == 1 {
            return hideCompanions()
        }
        let root = companionsRoot(for: chatId)
        root.initialSection = section
        inspector.setViewControllers([root], animated: false)
        revealInspector()
    }

    /// A companion screen (terminal, subagent, side chat) in the inspector,
    /// over the session's panel so Back returns to it.
    /// The middle of the sidebar's bottom toolbar while the sidebar shows: a
    /// session's composer rests level with it.
    func sidebarToolbarMidY(in window: UIWindow) -> CGFloat? {
        guard !isCollapsed, displayMode != .secondaryOnly else { return nil }
        return sidebar.toolbarMidY(in: window)
    }

    func showCompanion(_ vc: UIViewController, for chatId: String) {
        let root = companionsRoot(for: chatId)
        if inspectorShown, inspector.viewControllers.first === root {
            inspector.setViewControllers([root, vc], animated: true)
        } else {
            inspector.setViewControllers([root, vc], animated: false)
            revealInspector()
        }
    }

    /// A companion closed itself (its shell ended, its side chat archived).
    func closeCompanion(_ vc: UIViewController) {
        if inspector.viewControllers.count > 1, inspector.viewControllers.last === vc {
            inspector.popViewController(animated: true)
        } else {
            hideCompanions()
        }
    }

    func hideCompanions() {
        view.endEditing(true)
        hide(.inspector)
        if let mode = modeBeforeInspector {
            modeBeforeInspector = nil
            UIView.animate(withDuration: 0.3) { self.preferredDisplayMode = mode }
        }
    }

    private func companionsRoot(for chatId: String) -> CompanionsViewController {
        let root: CompanionsViewController
        if inspectorChatId == chatId, let existing = inspector.viewControllers.first as? CompanionsViewController {
            root = existing
        } else {
            inspectorChatId = chatId
            root = CompanionsViewController(app: app, chatId: chatId, inSheet: false)
            root.close = { [weak self] in self?.hideCompanions() }
            root.showsClose = isCollapsed
            root.open = { [weak self] vc in self?.inspector.pushViewController(vc, animated: true) }
            root.openSideChat = { [weak self] id in
                guard let self, let vc = SessionViewController(app: self.app, chatId: id) else { return }
                vc.isCompanion = true
                self.inspector.pushViewController(vc, animated: true)
            }
        }
        if let session = sessionController(chatId) {
            root.onOpenFiles = FileBrowserEntry.opener(for: session)
        }
        return root
    }

    /// The open session this overview belongs to, in the column or the tab shell.
    private func sessionController(_ chatId: String) -> SessionViewController? {
        if let session = detail.viewControllers.compactMap({ $0 as? SessionViewController }).first(where: { $0.chatId == chatId }) {
            return session
        }
        return tabs.session(chatId: chatId)
    }

    /// Narrow windows (iPad portrait, the unfolded Duo) can't fit sidebar,
    /// session and inspector: the sidebar steps aside while it shows.
    private func revealInspector() {
        if view.bounds.width < 1100, displayMode != .secondaryOnly, modeBeforeInspector == nil {
            modeBeforeInspector = preferredDisplayMode
            UIView.animate(withDuration: 0.3) { self.preferredDisplayMode = .secondaryOnly }
        }
        show(.inspector)
    }

    /// Another session came up: the open panel follows it.
    private func followInspector(to chatId: String) {
        guard inspectorShown, inspectorChatId != chatId else { return }
        inspector.setViewControllers([companionsRoot(for: chatId)], animated: false)
    }

    /// A session was closed in the tab shell (compact): widening shouldn't
    /// bring it back.
    func sessionDidClose(_ chatId: String) {
        guard isCollapsed, currentChatId == chatId else { return }
        currentChatId = nil
        sidebar.currentChatId = nil
    }

    // MARK: Collapse / expand

    /// Narrowing to compact carries the open session into the tab shell; the
    /// column lets go of its copy (one live view per session). The page
    /// itself moves, at once: rebuilding it showed the list, then a loading
    /// page, under iPhone Duo's fold animation.
    func splitViewController(_ svc: UISplitViewController, topColumnForCollapsingToProposedTopColumn proposed: UISplitViewController.Column) -> UISplitViewController.Column {
        // The companions panel rides along: folded, UIKit shows the
        // inspector as a sheet over the tab shell (with a Close button).
        // The sidebar comes back with the width (it stepped aside for the
        // inspector).
        if let mode = modeBeforeInspector { preferredDisplayMode = mode }
        modeBeforeInspector = nil
        (inspector.viewControllers.first as? CompanionsViewController)?.showsClose = true
        if let session = detail.viewControllers.first as? SessionViewController {
            // The tab shell has its own way back; the column's buttons stay.
            session.navigationItem.leftBarButtonItems = nil
            session.relocating = true
            detail.setViewControllers([], animated: false)
            tabs.adoptSession(session)
            session.relocating = false
            return .compact
        }
        let chatId = currentChatId
        DispatchQueue.main.async {
            if self.detail.viewControllers.first is SessionViewController {
                self.detail.setViewControllers([], animated: false)
            }
            if let chatId { self.tabs.openSession(chatId) }
        }
        return .compact
    }

    /// Widening back brings the session last open in the tab shell into the
    /// main column (or the new-session page when none was).
    func splitViewController(_ svc: UISplitViewController, displayModeForExpandingToProposedDisplayMode proposed: UISplitViewController.DisplayMode) -> UISplitViewController.DisplayMode {
        (inspector.viewControllers.first as? CompanionsViewController)?.showsClose = false
        // The session page moves back as it is (see collapsing above).
        if let session = tabs.releaseSession() {
            currentChatId = session.chatId
            sidebar.currentChatId = session.chatId
            detail.setViewControllers([session], animated: false)
            session.relocating = false
            return proposed
        }
        DispatchQueue.main.async {
            let current = self.currentChatId
            self.tabs.popToFrontPage()
            let shown = (self.detail.viewControllers.first as? SessionViewController)?.chatId
            if let chatId = current {
                if shown != chatId {
                    guard let session = SessionViewController(app: self.app, chatId: chatId) else {
                        return self.showSessionOpenError()
                    }
                    self.detail.setViewControllers([session], animated: false)
                }
                self.sidebar.currentChatId = chatId
            } else if self.detail.viewControllers.isEmpty {
                self.showDraft(prompt: nil, focus: false)
            }
        }
        return proposed
    }
}

extension SplitRootController: UIGestureRecognizerDelegate {
    func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        guard !isCollapsed else { return false }
        if gestureRecognizer === sidebarPan {
            return currentPane() == .sessions
        }
        guard gestureRecognizer === edgePan else { return false }
        // A full-screen cover (remote desktop, welcome) owns the screen.
        if let presented = presentedViewController, presented.modalPresentationStyle == .fullScreen {
            return false
        }
        guard let pan = gestureRecognizer as? UIPanGestureRecognizer, let edge = claimedEdge(pan) else { return false }
        let velocity = pan.velocity(in: pan.view)
        guard DuoPaneGesture.isClearlyHorizontal(dx: velocity.x, dy: velocity.y) else { return false }
        // The system back swipe owns a pushed screen's screen-edge.
        if edge == .leading,
           detail.viewControllers.count > 1,
           detail.interactivePopGestureRecognizer?.isEnabled != false,
           pan.location(in: detail.view).x < 24 {
            return false
        }
        let point = pan.location(in: detail.view)
        if let hit = detail.view.hitTest(point, with: nil) {
            if hit.isInsideComposer { return false }
            if hit.isInsideHorizontalScroll { return false }
        }
        return true
    }

    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
        guard gestureRecognizer === edgePan else { return true }
        guard let window = view.window else { return false }
        let point = touch.location(in: window)
        guard DuoPaneGesture.accepts(point: point, chatColumn: chatColumnFrameInWindow()) else { return false }
        let hit = touch.view
        if hit?.isInsideComposer == true || hit?.isInsideHorizontalScroll == true { return false }
        return true
    }

    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
        false
    }
}

private extension UIView {
    var isInsideComposer: Bool {
        var view: UIView? = self
        while let current = view {
            if current is ComposerBar { return true }
            view = current.superview
        }
        return false
    }

    /// A code block or table that can move sideways keeps its own pan.
    var isInsideHorizontalScroll: Bool {
        var view: UIView? = self
        while let current = view {
            if let scroll = current as? UIScrollView,
               scroll.contentSize.width > scroll.bounds.width + 1,
               scroll.alwaysBounceHorizontal || scroll.contentSize.width > scroll.bounds.width + 1 {
                return true
            }
            view = current.superview
        }
        return false
    }
}

/// The iPad sidebar: the phone's session list in its own navigation stack
/// (sections, folders, Archived push inside it), search in the bar, Settings
/// and the list menu on the trailing edge of that bar, and new session in
/// the toolbar.
final class SidebarViewController: UIViewController, UISearchResultsUpdating {
    private let app: AppModel
    private let list: SessionsViewController
    private let nav: UINavigationController
    private let search = UISearchController(searchResultsController: nil)
    private var voiceBar: VoiceBarItem?
    /// A zero-size, invisible toolbar item: where it lands is the middle of
    /// the toolbar's row. iOS 26 draws the toolbar outside `nav.toolbar`
    /// (that view isn't even in the window), so the row can't be measured
    /// any other public way.
    private let toolbarProbe = UIView(frame: .zero)
    private var voiceToken: AnyObject?
    private var workspaceToken: AnyObject?

    var currentChatId: String? {
        get { list.currentChatId }
        set { list.currentChatId = newValue }
    }

    /// The vertical middle of the bottom toolbar's buttons, in `window`.
    func toolbarMidY(in window: UIWindow) -> CGFloat? {
        guard !nav.isToolbarHidden, toolbarProbe.window === window else { return nil }
        return toolbarProbe.convert(CGPoint.zero, to: window).y
    }

    init(app: AppModel) {
        self.app = app
        self.list = SessionsViewController(app: app)
        self.nav = MainTabController.nav(list)
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        addChild(nav)
        nav.view.frame = view.bounds
        nav.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(nav.view)
        nav.didMove(toParent: self)

        _ = list.view
        search.searchResultsUpdater = self
        search.obscuresBackgroundDuringPresentation = false
        search.hidesNavigationBarDuringPresentation = false
        search.searchBar.placeholder = "Search"
        search.searchBar.searchTextField.accessibilityIdentifier = "sidebar-search"
        list.navigationItem.searchController = search
        list.navigationItem.hidesSearchBarWhenScrolling = false
        list.navigationItem.preferredSearchBarPlacement = .stacked
        let settings = UIBarButtonItem(image: UIImage(systemName: "gearshape"), primaryAction: UIAction { [weak self] _ in
            self?.router?.showSettings()
        })
        settings.accessibilityLabel = "Settings"
        settings.accessibilityIdentifier = "sidebar-settings"
        let compose = UIBarButtonItem(image: UIImage(systemName: "plus"), primaryAction: UIAction { [weak self] _ in
            self?.router?.presentNewSession(prompt: nil)
        })
        compose.style = .prominent
        compose.tintColor = Palette.accent
        compose.accessibilityLabel = "New session"
        compose.accessibilityIdentifier = "new-session"
        // The list installs the menu. Settings joins it, trailingmost, so
        // the title shares that row.
        var trailing = [settings]
        trailing += list.navigationItem.rightBarButtonItems ?? []
        list.navigationItem.rightBarButtonItems = trailing
        let hide = UIBarButtonItem(image: UIImage(systemName: "sidebar.left"), primaryAction: UIAction { [weak self] _ in
            (self?.splitViewController as? SplitRootController)?.setSidebarShown(false)
        })
        hide.accessibilityLabel = "Hide Sidebar"
        hide.accessibilityIdentifier = "sidebar-hide"
        list.navigationItem.leftBarButtonItem = hide
        toolbarProbe.isUserInteractionEnabled = false
        let probe = UIBarButtonItem(customView: toolbarProbe)
        probe.hidesSharedBackground = true
        probe.sharesBackground = false
        probe.isAccessibilityElement = false
        list.toolbarItems = [.flexibleSpace(), probe, compose]
        nav.isToolbarHidden = false
        // Voice beside compose, once a host can run it.
        let voiceBar = VoiceBarItem(app: app, host: self)
        self.voiceBar = voiceBar
        let syncVoice = { [weak self, weak voiceBar] in
            guard let self, let voiceBar else { return }
            let items = voiceBar.visible ? [.flexibleSpace(), probe, voiceBar.item, compose] : [.flexibleSpace(), probe, compose]
            if self.list.toolbarItems?.count != items.count {
                self.list.setToolbarItems(items, animated: self.view.window != nil)
            }
        }
        voiceToken = app.voice.observe(syncVoice)
        workspaceToken = app.observe(syncVoice)
        syncVoice()

        // A hairline between the sidebar and the main column.
        let edge = UIView()
        edge.backgroundColor = Palette.hairline
        edge.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(edge)
        NSLayoutConstraint.activate([
            edge.topAnchor.constraint(equalTo: view.topAnchor),
            edge.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            edge.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            edge.widthAnchor.constraint(equalToConstant: 1 / max(1, traitCollection.displayScale)),
        ])
    }

    /// The split wraps the sidebar in a navigation controller of its own; its
    /// bar would sit empty above the sidebar's, pushing title and search down.
    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        navigationController?.setNavigationBarHidden(true, animated: false)
    }

    func updateSearchResults(for searchController: UISearchController) {
        list.query = searchController.searchBar.text ?? ""
    }

    func focusSearch() {
        nav.popToRootViewController(animated: false)
        search.searchBar.becomeFirstResponder()
    }

    func showSessions() {
        search.isActive = false
        search.searchBar.text = ""
        list.query = ""
        nav.popToRootViewController(animated: false)
    }
}

extension UIViewController {
    /// The shell's router (tabs or split), wherever this controller sits.
    var router: AppRouter? { view.window?.rootViewController as? AppRouter }
}
