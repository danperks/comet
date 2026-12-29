import UIKit

/// One session: virtualized transcript under a glass bottom stack (status
/// pill, queue, composer or question panel) that rides the keyboard.
final class SessionViewController: UIViewController, UIGestureRecognizerDelegate {
    private let app: AppModel
    let chatId: String
    private let source: SessionSource
    private lazy var relay = FrameRelay { [weak self] in self?.applyFrame() }
    private lazy var engine = TranscriptView(text: TextEngine.shared, listener: relay)
    private lazy var list = TranscriptListView(engine: engine)
    private let composer = ComposerBar()
    private let questions = QuestionPanel()
    private lazy var promptAnswers = AgentPromptAnswers(chatId: chatId, app: app)
    private let queue = QueuePanel()
    private let pill = StatusPill()
    private let titleButton = SessionTitleButton()
    /// New chat. Taken off the bar on an Agent coordinator; put back on any
    /// other chat. Rightmost-first, it sits just after ⋯.
    private var newChatItem: UIBarButtonItem!
    private var voiceItem: UIBarButtonItem!
    private var browserItem: UIBarButtonItem!
    private var terminalItem: UIBarButtonItem!
    /// "Open in Cursor" on a Cursor Cloud agent's chat.
    private var cursorItem: UIBarButtonItem!
    private var transcriptWorkspaceToken: AnyObject?
    /// Shown beside another session (the inspector holds a side chat): it
    /// isn't the split's current session.
    var isCompanion = false
    /// A Cloud chat out of credits says so once, above the composer.
    private let creditsNotice = CloudCreditsNotice()
    private let bottom = UIStackView()
    private var bottomRest: NSLayoutConstraint?
    private let jump = Glass.circleButton(symbol: "arrow.down", size: 40, pointSize: 15)
    /// One-shot "↑ N unread" for a chat reopened with messages from others
    /// (agent replies, subagent deliveries) since the last visit.
    private let unreadJump = UnreadJumpButton()
    /// The first unread message's row, while the button is offered.
    private var unreadRowKey: UInt64?
    private var unreadResolved = false
    private var shown = SessionChrome()
    /// Header last drawn. A chrome refresh compares this, so a snapshot that
    /// arrives after viewDidLoad can still hide New chat and swap the icon.
    private var shownAgentChrome: AgentSessionChrome?
    /// Workspace snapshots (the Agent list landing) re-read the header even
    /// when the chrome strings themselves don't change.
    private var workspaceToken: AnyObject?
    private let openedAt = CACurrentMediaTime()
    private var reportedOpen = false
    private var forking = false

    init?(app: AppModel, chatId: String) {
        guard let source = app.sessionSource(chatId) else { return nil }
        self.app = app
        self.chatId = chatId
        self.source = source
        super.init(nibName: nil, bundle: nil)
        hidesBottomBarWhenPushed = true
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        // The app can be killed in the background: the draft goes to disk first.
        backgroundObserver = NotificationCenter.default.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
            self?.saveDraft()
        }
        SpaceIconStore.shared.app = app
        iconObserver = NotificationCenter.default.addObserver(forName: SpaceIconStore.didChange, object: nil, queue: .main) { [weak self] _ in
            guard let self else { return }
            self.applyChromeTitle(self.source.chrome)
        }
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: SessionViewController, _) in
            self.applyChromeTitle(self.source.chrome)
        }
        navigationItem.largeTitleDisplayMode = .never
        // The title opens the overview (files, agents, side chats, terminals).
        titleButton.addAction(UIAction { [weak self] _ in
            // The overview is files, side chats and terminals: a host's.
            guard let self, !self.isCursorCloud else { return }
            self.showCompanions(section: nil)
        }, for: .touchUpInside)
        navigationItem.titleView = titleButton
        // System overflow carries the old deck's actions. iPhone Duo relocates
        // navigationItem groups into the vertical bar; a custom toolbar would stay put.
        let plus = UIBarButtonItem(title: "New chat", image: UIImage(systemName: "plus"), primaryAction: UIAction { [weak self] _ in
            guard let self else { return }
            SiblingChat.present(from: self, chatId: self.chatId, app: self.app)
        })
        plus.accessibilityLabel = "New chat"
        plus.accessibilityIdentifier = "session-new-chat"
        if #available(iOS 27.0, *) {
            plus.visibilityPriority = .high
        }
        newChatItem = plus
        let voice = UIBarButtonItem(title: "Voice", image: UIImage(systemName: "waveform"), primaryAction: UIAction { [weak self] _ in
            guard let self else { return }
            self.presentVoiceStage(app: self.app, source: nil)
        })
        voice.accessibilityIdentifier = "session-voice"
        let browser = Self.makeBrowserBarItem { [weak self] in
            self?.openBrowser()
        }
        let terminal = UIBarButtonItem(title: "Terminal", image: UIImage(systemName: "apple.terminal"), primaryAction: UIAction { [weak self] _ in
            self?.openTerminal()
        })
        terminal.accessibilityIdentifier = "session-terminal"
        if #available(iOS 27.0, *) {
            voice.visibilityPriority = .standard
            terminal.visibilityPriority = .standard
        }
        voiceItem = voice
        browserItem = browser
        terminalItem = terminal
        let cursor = UIBarButtonItem(title: "Open in Cursor", image: UIImage(systemName: "arrow.up.right.square"), primaryAction: UIAction { [weak self] _ in
            self?.openInCursor()
        })
        cursor.accessibilityIdentifier = "session-open-in-cursor"
        cursorItem = cursor
        navigationItem.leftItemsSupplementBackButton = false
        navigationItem.additionalOverflowItems = sessionOverflow(title: "", subtitle: "")
        installSessionNavItems(showsNewChat: true)
        ZeronSessionHooks.attach(self, chatId: chatId, app: app, composer: composer)
        RunningSubagentsPresenter.attach(self, list: list, app: app, onOpen: { [weak self] id in
            self?.list.onOpenChat?(id)
        })

        list.frame = view.bounds
        list.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        list.accessibilityIdentifier = "transcript"
        list.imageLoader = { [weak self] ref, iv in self?.source.loadImage(ref, into: iv) }
        list.imageFetcher = { [weak self] ref in await self?.source.image(ref) }
        // Hidden while following (the runway glide and tail spring travel).
        // An error card's "Log in": that provider's sign-in, started at once.
        list.onAction = { [weak self] action in
            guard let self else { return }
            if action.hasPrefix("resend:") {
                let text = String(action.dropFirst("resend:".count))
                _ = self.source.send(text: text, images: [], mode: .queue)
                return
            }
            // A coordinator's ask card: the pick goes to the Agent's host.
            if self.promptAnswers.handle(action, from: self) { return }
            guard action == "sign-in", let target = self.source.signInTarget() else { return }
            let accounts = AgentAccountsViewController(app: self.app, target: target, signIn: true)
            let nav = UINavigationController(rootViewController: accounts)
            if let sheet = nav.sheetPresentationController {
                sheet.detents = [.medium(), .large()]
                sheet.prefersGrabberVisible = true
            }
            self.present(nav, animated: true)
        }
        list.onSubagent = { [weak self] doc, title, running in
            guard let self else { return }
            self.presentCompanion(SubagentViewController(app: self.app, parentId: self.chatId, docId: doc, title: title, running: running))
        }
        list.onOpenChat = { [weak self] id in
            guard let self, id != self.chatId else { return }
            // On the phone the sender's chat pushes over this one, so Back
            // returns here; beside the iPad sidebar it takes the detail.
            if self.mainShell != nil, let nav = self.navigationController {
                guard let session = SessionViewController(app: self.app, chatId: id) else { return }
                nav.pushViewController(session, animated: true)
            } else {
                self.router?.openSession(id)
            }
        }
        list.onOpenFile = { [weak self] link in
            guard let self else { return }
            TranscriptFileOpener.open(link, chatId: self.chatId, app: self.app, from: self)
        }
        list.proxyHostProvider = { [weak self] in
            guard let self else { return nil }
            return self.app.onlineProxyHost(forChatId: self.chatId)
        }
        list.onOpenProxiedURL = { [weak self] url, deviceId in
            guard let self else { return }
            if let router = self.router {
                router.openBrowser(url: url, deviceId: deviceId, scopeKey: self.chatId)
            } else {
                let browser = ProxiedBrowserViewController(app: self.app, url: url, initialDeviceId: deviceId, scopeKey: self.chatId)
                browser.modalPresentationStyle = .fullScreen
                self.present(browser, animated: true)
            }
        }
        list.canForkFromHere = { [weak self] in
            guard let self, !self.isCursorCloud, self.app.client?.agentForChat(chatId: self.chatId) == nil else {
                return false
            }
            return self.source.supportsForkAtMessage
        }
        list.onForkFromHere = { [weak self] entryId in
            self?.fork(untilEntryId: entryId)
        }
        list.onDistanceFromBottom = { [weak self] d in
            guard let self else { return }
            self.setJumpVisible(d > 140 && !self.list.following)
            // Scrolled up to the first unread message by hand: the offer is spent.
            if let key = self.unreadRowKey, self.list.rowTopIsInView(key: key) {
                self.dismissUnreadJump()
            }
        }
        view.addSubview(list)
        // Tapping the transcript puts the composer (and keyboard) away.
        let dismissTap = UITapGestureRecognizer(target: self, action: #selector(dismissComposer))
        dismissTap.cancelsTouchesInView = false
        dismissTap.delegate = self
        list.addGestureRecognizer(dismissTap)
        setContentScrollView(list, for: .top)
        list.topEdgeEffect.style = .soft
        list.bottomEdgeEffect.isHidden = true

        composer.attachMenu = { [weak self] in
            guard let self else { return UIMenu() }
            return AttachmentPicker.menu(host: self, limit: 8 - self.composer.images.count) { [weak self] in self?.composer.addImages($0) }
        }
        // The model chip opens the picker sheet (tabs per provider).
        composer.onChipTap = { [weak self] id, _ in
            guard let self, id == "model", let picker = self.source.modelPicker() else { return }
            self.present(picker, animated: true)
        }
        composer.onSend = { [weak self] text, images, mode in
            guard let self else { return .kept }
            if self.editingQueueId != nil {
                self.endEdit(commit: text)
                return .replaced
            }
            // An immediate send (new turn, steer, stop-and-send) gets the
            // desktop runway; a message queued behind a live turn keeps the
            // live turn's runway and just follows.
            let queued = self.shown.running && mode == .queue
            // Out of credits, a Cloud send can't wake its machine: say so
            // (with a way to add some) instead of a send that never lands.
            if self.cloudOutOfCredits {
                self.creditsNotice.nudge()
                return .kept
            }
            guard self.source.send(text: text, images: images, mode: mode) else { return .kept }
            // Sending puts the keyboard away (the composer rests as the capsule).
            DispatchQueue.main.async { self.composer.resignFirstResponder() }
            if queued { self.list.expectQueuedTurn() } else { self.list.beginOwnTurn() }
            return .sent
        }
        composer.onStop = { [weak self] in self?.source.stop() }
        composer.text = Drafts.load(chatId)
        composer.mentionSearch = { [weak self] q in await self?.source.searchFiles(q) ?? [] }
        composer.chatMentionSearch = { [weak self] q in
            self.map { ChatMentions.candidates(app: $0.app, query: q, excluding: $0.chatId) } ?? []
        }
        composer.onHeightChange = { [weak self] in self?.view.setNeedsLayout() }
        questions.onSubmit = { [weak self] answers in
            guard let self, let id = self.shown.questions?.requestId else { return }
            self.source.answer(requestId: id, answers: answers)
        }
        questions.onHeightChange = { [weak self] in self?.view.setNeedsLayout() }
        queue.onAction = { [weak self] id, action in
            guard let self else { return }
            if action == .edit { self.beginEdit(id) } else { self.source.queueAction(id, action) }
        }
        pill.onTap = { [weak self] in
            guard let self else { return }
            if self.editingQueueId != nil { self.endEdit(commit: nil) }
            if case .notDelivered = self.shown.banner {
                self.source.retryDelivery()
            }
        }
        // Watched whatever the row says now: a just-created Cloud chat's row
        // may not have arrived yet.
        cloudToken = app.cloud.observe { [weak self] in
            guard let self, self.isCloud else { return }
            self.render(animated: true)
        }

        bottom.axis = .vertical
        bottom.spacing = 8
        bottom.alignment = .fill
        bottom.translatesAutoresizingMaskIntoConstraints = false
        // The working banner, only as wide as its words. Companions live in
        // the pill bar (ComposerPills), pinned at its trailing edge.
        let pillRow = UIStackView(arrangedSubviews: [pill, UIView()])
        pillRow.axis = .horizontal
        pillRow.alignment = .center
        creditsNotice.onAddCredits = { [weak self] in
            guard let self else { return }
            CloudRoutes.openBilling(app: self.app, from: self)
        }
        creditsNotice.isHidden = true
        for v in [creditsNotice, pillRow, queue, questions, composer] { bottom.addArrangedSubview(v) }
        questions.isHidden = true
        queue.isHidden = true
        // Hidden panels start dematerialized so their first appearance grows in.
        questions.setGlassVisible(false, animated: false)
        queue.setGlassVisible(false, animated: false)
        pillRow.isHidden = true
        view.addSubview(bottom)
        // Transcript fades into the background behind the composer, like the
        // nav bar's edge effect at the top. A gradient overlay (not a mask on
        // the scroll view) so scrolling never renders offscreen.
        bottomFade.translatesAutoresizingMaskIntoConstraints = false
        view.insertSubview(bottomFade, belowSubview: bottom)
        NSLayoutConstraint.activate([
            bottomFade.topAnchor.constraint(equalTo: bottom.topAnchor, constant: -44),
            bottomFade.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            bottomFade.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            bottomFade.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])

        jump.addAction(UIAction { [weak self] _ in self?.list.scrollToBottom(animated: true) }, for: .touchUpInside)
        jump.accessibilityIdentifier = "jump-to-latest"
        jump.accessibilityLabel = "Jump to latest"
        jump.alpha = 0
        jump.transform = CGAffineTransform(scaleX: 0.6, y: 0.6)
        view.addSubview(jump)

        unreadJump.addAction(UIAction { [weak self] _ in self?.jumpToFirstUnread() }, for: .touchUpInside)
        unreadJump.alpha = 0
        unreadJump.isHidden = true
        unreadJump.transform = CGAffineTransform(scaleX: 0.6, y: 0.6)
        view.addSubview(unreadJump)

        NSLayoutConstraint.activate([
            unreadJump.centerXAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerXAnchor),
            unreadJump.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 12),
            // Full width on phones; a centered reading column on iPad/landscape.
            bottom.centerXAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerXAnchor),
            bottom.leadingAnchor.constraint(greaterThanOrEqualTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 12),
            bottom.widthAnchor.constraint(lessThanOrEqualToConstant: 768),
            {
                let fill = bottom.widthAnchor.constraint(equalTo: view.safeAreaLayoutGuide.widthAnchor, constant: -24)
                fill.priority = .defaultHigh
                return fill
            }(),
            jump.trailingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -16),
            jump.bottomAnchor.constraint(equalTo: bottom.topAnchor, constant: -12),
        ])
        bottomRest = pinAboveKeyboard(bottom)

        source.onChange = { [weak self] in self?.render(animated: true) }
        // Agents can land in a later snapshot without the title string moving.
        workspaceToken = app.observe { [weak self] in self?.refreshHeaderIfNeeded() }
        source.attach(engine)
        render(animated: false)
        app.markSeen(chatId)
        Self.liveSessions[chatId] = WeakSession(self)
        // The transcript's rows that name other chats (a delegated
        // chat's start line: Working, Needs you) read them again.
        transcriptWorkspaceToken = app.observeWorkspace { [weak self] in self?.engine.workspaceChanged() }
    }

    // MARK: Companions (subagents, side chats, terminals)

    private final class WeakSession {
        weak var session: SessionViewController?
        init(_ session: SessionViewController) { self.session = session }
    }

    nonisolated(unsafe) private static var liveSessions: [String: WeakSession] = [:]

    /// The session screen showing `chatId`, if one is open.
    static func live(_ chatId: String) -> SessionViewController? {
        liveSessions[chatId]?.session
    }

    /// Text into the composer (terminal output, say), after what's there.
    func appendToComposer(_ text: String) {
        let current = composer.text
        composer.text = current.isEmpty ? text : current + (current.hasSuffix("\n") ? "" : "\n") + text
        saveDraft()
    }

    private var parentId: String? { app.row(chatId)?.parentChatId }

    /// Title in the bar. The same words head the ⋯ menu and the deck.
    private func applyChromeTitle(_ c: SessionChrome) {
        let heading = sessionHeading(c)
        let decision = agentHeaderDecision(heading.subtitle)
        shownAgentChrome = decision
        navigationItem.title = heading.title
        titleButton.set(title: heading.title, subtitle: decision.subtitle, icon: headerIcon(decision, side: 22))
        navigationItem.additionalOverflowItems = sessionOverflow(title: heading.title, subtitle: decision.subtitle)
        setNewChatVisible(decision.showsNewChat && !isCursorCloud)
    }

    /// Redraw the title when the chat's heading or its Agent decision moved.
    private func refreshHeaderIfNeeded() {
        let c = source.chrome
        let heading = sessionHeading(c)
        if navigationItem.title != heading.title || agentHeaderDecision(heading.subtitle) != shownAgentChrome {
            applyChromeTitle(c)
        }
    }

    /// "Subagent" / "Side chat" over its parent, or the chat's own title over where it runs.
    private func sessionHeading(_ c: SessionChrome) -> (title: String, subtitle: String) {
        if let parentId {
            let label = app.row(chatId)?.delegated == true ? "Subagent" : "Side chat"
            return (label, app.row(parentId)?.title ?? "")
        }
        return (c.title, c.subtitle)
    }

    /// The open chat, when it is an Agent's coordinator.
    private func agentHeaderDecision(_ subtitle: String) -> AgentSessionChrome {
        agentSessionChrome(isSideChat: parentId != nil, subtitle: subtitle, coordinator: coordinatorChrome())
    }

    private func coordinatorChrome() -> AgentCoordinatorChrome? {
        // The client is how the Agent button finds a coordinator; the row
        // list carries the same look once the snapshot has been copied.
        if let row = app.client?.agentForChat(chatId: chatId) {
            return AgentCoordinatorChrome(deviceName: row.deviceName, look: AgentLook(row))
        }
        if let vm = app.agents.first(where: { $0.chatId == chatId }) {
            return AgentCoordinatorChrome(deviceName: vm.deviceName, look: vm.look)
        }
        return nil
    }

    /// The Agent's tile, or the project mark. Same sides as before: 22 in
    /// the bar, 40 in the deck.
    private func headerIcon(_ decision: AgentSessionChrome, side: CGFloat) -> UIImage? {
        if let look = decision.agentLook {
            return AgentTileView.image(look, side: side)
        }
        return projectMark(side: side)
    }

    /// New chat stays on ordinary chats and side chats, alone in `pinnedTrailingGroup`.
    private func setNewChatVisible(_ visible: Bool) {
        let showing = navigationItem.pinnedTrailingGroup?.barButtonItems.contains(where: { $0 === newChatItem }) ?? false
        guard showing != visible else { return }
        installSessionNavItems(showsNewChat: visible)
    }

    /// Remote Desktop, Voice, Browser, Terminal, and a coordinator's Agent are each a single-item
    /// `trailingItemGroups` entry (round buttons in the Duo vertical bar). New chat is
    /// the only pinned item.
    /// Pin stays in the system overflow menu.
    private var showsNewChatInBar = true

    /// Screen share became available (or went away), or the Agent button
    /// arrived; rebuild the trailing groups.
    func installSessionNavItemsFromChrome() {
        installSessionNavItems(showsNewChat: showsNewChatInBar)
    }

    private func installSessionNavItems(showsNewChat: Bool) {
        showsNewChatInBar = showsNewChat
        guard let newChatItem, let voiceItem, let browserItem, let terminalItem else { return }
        var actions = [voiceItem, browserItem, terminalItem]
        if let screen = ZeronSessionHooks.screenBarItem(self) {
            actions.insert(screen, at: 0)
        }
        if let agent = ZeronSessionHooks.agentBarItem(self) {
            actions.append(agent)
        }
        // A Cursor Cloud session has no host: no voice, browser, terminal,
        // screen or new chat beside it, only its page at Cursor.
        if isCursorCloud {
            actions = CursorCloud.url(app.row(chatId)) == nil ? [] : [cursorItem]
        }
        SessionNavInstall.apply(
            to: navigationItem,
            actions: actions,
            newChat: newChatItem,
            showsNewChat: showsNewChat && !isCursorCloud,
            overflow: navigationItem.additionalOverflowItems ?? UIDeferredMenuElement { _ in }
        )
    }

    /// Standard item: tap opens the proxied browser for this chat's host.
    static func makeBrowserBarItem(open: @escaping () -> Void) -> UIBarButtonItem {
        let item = UIBarButtonItem(title: "Browser", image: UIImage(systemName: "globe"), primaryAction: UIAction { _ in
            open()
        })
        item.accessibilityIdentifier = "session-browser"
        if #available(iOS 27.0, *) {
            item.visibilityPriority = .standard
        }
        return item
    }

    /// The project's logo, or its letter tile. No mark when the chat has no project.
    private func projectMark(side: CGFloat = 22) -> UIImage? {
        let own = app.session(chatId)
        let vm = own?.hasProject == true ? own : parentId.flatMap { app.session($0) }
        guard let vm, vm.hasProject else { return nil }
        if let id = vm.projectId, let icon = SpaceIconStore.shared.image(spaceId: id) {
            return ProjectTile.image(icon: icon, side: side)
        }
        return ProjectTile.image(name: vm.projectName, colorIndex: vm.colorIndex, side: side)
    }

    /// A companion screen (subagent, terminal, side chat): beside the
    /// session in the inspector where there's room, else on top of it.
    func presentCompanion(_ vc: UIViewController) {
        if !isCompanion, let split = splitViewController as? SplitRootController, !split.isCollapsed {
            split.showCompanion(vc, for: chatId)
        } else {
            navigationController?.pushViewController(vc, animated: true)
        }
    }

    func openSideChat(_ id: String) {
        guard let vc = SessionViewController(app: app, chatId: id) else {
            return Toast.show("Couldn't open the side chat", in: view.window)
        }
        // Beside or above its parent, never the split's current session.
        vc.isCompanion = true
        presentCompanion(vc)
    }

    /// The companions panel: the inspector beside the session, or a sheet.
    func showCompanions(section: CompanionsViewController.Section?) {
        if !isCompanion, let split = splitViewController as? SplitRootController, !split.isCollapsed {
            split.toggleCompanions(for: chatId, section: section)
            return
        }
        let hub = CompanionsViewController(app: app, chatId: chatId, inSheet: true)
        hub.initialSection = section
        hub.onOpenFiles = FileBrowserEntry.opener(for: self)
        let nav = UINavigationController(rootViewController: hub)
        nav.navigationBar.titleTextAttributes = [.font: Fonts.ui(.sansSemibold, 17), .foregroundColor: Palette.text]
        nav.navigationBar.tintColor = Palette.text
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.medium(), .large()]
            sheet.prefersGrabberVisible = true
            sheet.prefersScrollingExpandsWhenScrolledToEdge = false
            #if DEBUG
            // Screenshots: `-companions-large` opens it at full height.
            if ProcessInfo.processInfo.arguments.contains("-companions-large") { sheet.selectedDetentIdentifier = .large }
            #endif
        }
        hub.open = { [weak self, weak nav] vc in
            nav?.dismiss(animated: true)
            self?.navigationController?.pushViewController(vc, animated: true)
        }
        hub.openSideChat = { [weak self, weak nav] id in
            nav?.dismiss(animated: true)
            self?.openSideChat(id)
        }
        present(nav, animated: true)
    }

    /// A Cursor Cloud agent chat or a Grok Bot (no host behind it).
    private var isCursorCloud: Bool { CursorCloud.isSession(chatId, row: app.row(chatId)) }

    private func openInCursor() {
        guard let url = CursorCloud.url(app.row(chatId)) else { return }
        UIApplication.shared.open(url)
    }

    func openTerminal() {
        guard !isCursorCloud else { return }
        let tabs = app.terminals.tabs(for: chatId)
        presentCompanion(TerminalViewController(app: app, chatId: chatId, tab: tabs.first(where: \.isLive)))
    }

    func openBrowser() {
        let deviceId = app.onlineProxyHost(forChatId: chatId)?.id
        if let router {
            router.openBrowser(url: nil, deviceId: deviceId, scopeKey: chatId)
        } else {
            let browser = ProxiedBrowserViewController(app: app, url: nil, initialDeviceId: deviceId, scopeKey: chatId)
            browser.modalPresentationStyle = .fullScreen
            present(browser, animated: true)
        }
    }

    override var keyCommands: [UIKeyCommand]? {
        [
            UIKeyCommand(title: "Terminal", action: #selector(terminalCommand), input: "j", modifierFlags: .command),
            UIKeyCommand(title: "Agents, Side Chats & Terminals", action: #selector(companionsCommand), input: "0", modifierFlags: [.command, .alternate]),
        ]
    }

    @objc private func terminalCommand() { openTerminal() }
    @objc private func companionsCommand() { showCompanions(section: nil) }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        // Coming back on screen (e.g. after a second copy of this chat was
        // popped and detached it): live again.
        if hasAppeared { source.reattach() }
    }

    private var hasAppeared = false
    /// Set by the split for the moment it moves this page between its
    /// shells, so the move doesn't read as closing the session.
    var relocating = false
    private var backgroundObserver: NSObjectProtocol?
    private var iconObserver: NSObjectProtocol?

    deinit {
        if let backgroundObserver { NotificationCenter.default.removeObserver(backgroundObserver) }
        if let iconObserver { NotificationCenter.default.removeObserver(iconObserver) }
    }

    // MARK: Opening (loader, then the transcript)

    /// Shown while a pushed session loads.
    private let loader = StatusGlyph(.spinner)
    /// The transcript waits for the push to land before showing: the soft
    /// edge effect under the bar can't pick up content that appears mid-push
    /// (it read crisp under the title, then the effect snapped on). The page
    /// slides in with a loader; the transcript fades in once the push is
    /// done and its rows are laid out.
    private var holdingTranscript = false
    private var landed = false

    override func viewIsAppearing(_ animated: Bool) {
        super.viewIsAppearing(animated)
        // First appearance by an animated push (the new-session handoff and
        // unanimated column swaps reveal their own way).
        guard animated, !hasAppeared, transitionCoordinator != nil, list.alpha > 0 else { return }
        holdingTranscript = true
        list.alpha = 0
        if loader.superview == nil {
            loader.translatesAutoresizingMaskIntoConstraints = false
            view.insertSubview(loader, aboveSubview: list)
            NSLayoutConstraint.activate([
                loader.centerXAnchor.constraint(equalTo: view.centerXAnchor),
                loader.centerYAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerYAnchor, constant: -40),
                loader.widthAnchor.constraint(equalToConstant: 12),
                loader.heightAnchor.constraint(equalToConstant: 12),
            ])
            loader.transform = CGAffineTransform(scaleX: 1.75, y: 1.75)
        }
        loader.alpha = 1
        loader.accessibilityIdentifier = "session-loading"
    }

    /// Says why a transcript with nothing in it has nothing in it. Built on first use:
    /// most sessions never need it.
    private var emptyNoticeRow: (stack: UIStackView, glyph: StatusGlyph, label: UILabel)?

    private func renderEmptyNotice(_ notice: SessionChrome.EmptyNotice?) {
        guard let notice else {
            emptyNoticeRow?.stack.isHidden = true
            return
        }
        // It's the answer the loader was holding out for: there's nothing to reveal.
        if holdingTranscript {
            reportedOpen = true
            showTranscriptIfReady()
        }
        let row = emptyNoticeRow ?? makeEmptyNotice()
        emptyNoticeRow = row
        row.label.text = notice.text
        row.glyph.kind = notice.isWorking ? .spinner : .dot(Palette.warning)
        row.stack.isHidden = false
    }

    private func makeEmptyNotice() -> (stack: UIStackView, glyph: StatusGlyph, label: UILabel) {
        let glyph = StatusGlyph(.none)
        glyph.setContentHuggingPriority(.required, for: .horizontal)
        let label = UILabel()
        label.font = Fonts.ui(.sans, 14)
        label.textColor = Palette.tertiary
        label.numberOfLines = 0
        label.textAlignment = .center
        label.accessibilityIdentifier = "session-empty-notice"
        let stack = UIStackView(arrangedSubviews: [glyph, label])
        stack.axis = .horizontal
        stack.alignment = .center
        stack.spacing = 8
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.isUserInteractionEnabled = false
        view.insertSubview(stack, aboveSubview: list)
        NSLayoutConstraint.activate([
            stack.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            stack.centerYAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerYAnchor, constant: -40),
            stack.leadingAnchor.constraint(greaterThanOrEqualTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 32),
            stack.trailingAnchor.constraint(lessThanOrEqualTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -32),
            glyph.widthAnchor.constraint(equalToConstant: 12),
            glyph.heightAnchor.constraint(equalToConstant: 12),
        ])
        return (stack, glyph, label)
    }

    /// Both conditions met (push landed, rows in): show the transcript.
    private func showTranscriptIfReady() {
        guard holdingTranscript, landed, reportedOpen else { return }
        holdingTranscript = false
        list.settleEdgeEffect()
        let reveal = {
            self.list.alpha = 1
            self.loader.alpha = 0
        }
        if UIAccessibility.isReduceMotionEnabled { return reveal() }
        UIView.animate(withDuration: 0.18, delay: 0, options: [.curveEaseOut, .allowUserInteraction], animations: reveal)
    }

    #if DEBUG
    private static var debugPickerShown = false
    private static var debugCompanionShown = false
    private static var debugSendDone = false

    /// `-companions`, `-terminal`, `-subagent <tool id>`, `-side-chat <id>`.
    private func debugOpenCompanion(_ args: [String]) {
        func value(_ flag: String) -> String? {
            args.firstIndex(of: flag).flatMap { $0 + 1 < args.count ? args[$0 + 1] : nil }
        }
        if args.contains("-companions") || args.contains("-companions-large") {
            showCompanions(section: nil)
        } else if args.contains("-terminal") {
            let vc = TerminalViewController(app: app, chatId: chatId, tab: nil)
            vc.script = args.contains("-terminal-demo") ? ["git log --oneline -5", "cargo test -p zeron-veil"] : []
            presentCompanion(vc)
        } else if let tool = value("-subagent"), let row = app.sessionSubagents(chatId).first(where: { $0.id == tool || $0.docId?.hasSuffix(tool) == true }), let doc = row.docId {
            presentCompanion(SubagentViewController(app: app, parentId: chatId, docId: doc, title: row.title, running: row.state == .running))
        } else if let side = value("-side-chat") {
            openSideChat(side)
        }
    }
    #endif

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        hasAppeared = true
        landed = true
        app.openChatIds.insert(chatId)
        if !isCompanion { (splitViewController as? SplitRootController)?.sessionDidAppear(chatId) }
        if !holdingTranscript { list.settleEdgeEffect() }
        #if DEBUG
        // Screenshots: `-model-picker` opens the picker once.
        if ProcessInfo.processInfo.arguments.contains("-model-picker"), !Self.debugPickerShown, let picker = source.modelPicker() {
            Self.debugPickerShown = true
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) { [weak self] in self?.present(picker, animated: true) }
        }
        #endif
        #if DEBUG
        // Screenshots: open a companion once.
        let args = ProcessInfo.processInfo.arguments
        if !Self.debugCompanionShown, !isCompanion, parentId == nil {
            Self.debugCompanionShown = true
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [weak self] in self?.debugOpenCompanion(args) }
        }
        // Rigs driving a real stack from outside: `-send-on-open <text>` sends once.
        if !Self.debugSendDone, !isCompanion, let i = args.firstIndex(of: "-send-on-open"), i + 1 < args.count {
            Self.debugSendDone = true
            _ = source.send(text: args[i + 1], images: [], mode: .queue)
        }
        #endif
        showTranscriptIfReady()
        if holdingTranscript {
            // Nothing to lay out (an empty or unreachable session): stop
            // holding eventually rather than spin forever.
            DispatchQueue.main.asyncAfter(deadline: .now() + 8) { [weak self] in
                guard let self, self.holdingTranscript else { return }
                self.reportedOpen = true
                self.showTranscriptIfReady()
            }
        }
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        // Leaving mid-edit: give the queued row back and the draft its place.
        if editingQueueId != nil { endEdit(commit: nil) }
        saveDraft()
    }

    /// Tear down only once the pop has really happened: an interactive
    /// swipe-back reports `isMovingFromParent` in viewWillDisappear too, and
    /// if it's cancelled the session stays on screen — detaching there left it
    /// frozen (no new updates) until you left and came back.
    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        app.openChatIds.remove(chatId)
        // Carried to the other shell (iPhone Duo folding or unfolding): it
        // left one stack for another and stays live. UIKit may report the
        // move late or not at all, so ask where the page is, not how it left.
        if relocating || navigationController?.viewControllers.contains(self) == true { return }
        if isMovingFromParent || navigationController == nil { teardown() }
    }

    /// Taken off a stack while not on screen (a pop-to-root under a pushed
    /// companion, the inspector reset for another chat): no disappear
    /// callback comes, so this is where it ends.
    override func didMove(toParent parent: UIViewController?) {
        super.didMove(toParent: parent)
        if parent == nil, !relocating { teardown() }
    }

    private var tornDown = false

    /// The session closed for good: stop following it (once).
    private func teardown() {
        guard !tornDown else { return }
        tornDown = true
        if Self.liveSessions[chatId]?.session === self { Self.liveSessions[chatId] = nil }
        // A side chat started here and left without a word: gone.
        if app.freshSideChats.contains(chatId), source.isUnused, Drafts.load(chatId).isEmpty, app.row(chatId)?.preview == nil {
            app.forgetFreshSideChat(chatId)
            app.delete(chatId)
        }
        if mainShell != nil, !isCompanion { (splitViewController as? SplitRootController)?.sessionDidClose(chatId) }
        source.detach()
        engine.close()
        app.markSeen(chatId)
    }

    // MARK: Arrival from the new-session draft (DraftHandoffAnimator)

    /// Content hidden until the handoff reveals it; the keyboard goes away
    /// with the draft (sending dismisses it).
    func prepareArrival() {
        loadViewIfNeeded()
        list.beginOwnTurn()
        list.alpha = 0
        bottom.alpha = 0
        view.layoutIfNeeded()
    }

    func arrivalComposerFrame(in window: UIWindow) -> CGRect? {
        view.layoutIfNeeded()
        return composer.convert(composer.bounds, to: window)
    }

    func arrivalBubbleFrame(in window: UIWindow) -> CGRect? {
        list.layoutIfNeeded()
        return list.firstUserBubble(in: window)
    }

    func revealArrivalComposer() { bottom.alpha = 1 }
    func revealArrivalTranscript() { list.alpha = 1 }
    func finishArrival() {
        list.alpha = 1
        bottom.alpha = 1
    }

    @objc private func dismissComposer() {
        if composer.textView.isFirstResponder { composer.resignFirstResponder() }
    }

    /// Controls in the transcript (tool rows, copy, disclosure) keep their taps.
    func gestureRecognizer(_ g: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
        var v = touch.view
        while let view = v, view !== list {
            if view is UIControl { return false }
            v = view.superview
        }
        return true
    }

    /// Putting the composer away rides along with the transcript's own taps
    /// (links, images). Tap recognizers are exclusive by default: this one
    /// won and every link tap was dropped.
    func gestureRecognizer(_ g: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
        other.view.map { $0 === list || $0.isDescendant(of: list) } ?? false
    }

    private let bottomFade = EdgeFadeOverlay()

    override func viewWillLayoutSubviews() {
        super.viewWillLayoutSubviews()
        bottomRest?.constant = -composerRestGap
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        let covered = view.bounds.maxY - bottom.frame.minY + 8
        let inset = max(0, covered - view.safeAreaInsets.bottom)
        if abs(list.contentInset.bottom - inset) > 0.5 {
            let following = list.following
            list.contentInset.bottom = inset
            list.verticalScrollIndicatorInsets.bottom = inset
            if following { list.contentOffset.y = list.maxOffsetY }
        }
    }

    // MARK: Queue editing (host lease)

    private var editingQueueId: String?
    private var stashedDraft = ""
    private var stashedImages: [StagedImage] = []
    /// The draft is parked in the stash (from the first edit until the last ends).
    private var stashed = false

    /// The user's own draft (never a queued message being edited).
    private func saveDraft() {
        Drafts.save(chatId, stashed ? stashedDraft : composer.text)
    }

    /// An edit lease is being requested (taps on other rows wait).
    private var editPending = false

    private func beginEdit(_ id: String) {
        guard !editPending else { return }
        editPending = true
        let switching = editingQueueId != nil
        if switching {
            // Row A goes back and the user's own draft returns right away, so
            // nothing of A's edit can be sent as a new message meanwhile.
            editingQueueId = nil
            restoreStash()
            composer.placeholder = shown.placeholder
            render(animated: true)
        }
        Task { @MainActor in
            defer { editPending = false }
            if switching { await source.finishEdit(text: nil) }
            guard let text = await source.beginEdit(id) else {
                let alert = UIAlertController(title: "Can't edit right now", message: "Another device is editing this message, or it was just sent.", preferredStyle: .alert)
                alert.addAction(UIAlertAction(title: "OK", style: .default))
                present(alert, animated: true)
                return
            }
            // Left the session while waiting: give the row straight back.
            guard view.window != nil else {
                await source.finishEdit(text: nil)
                return
            }
            if !stashed {
                stashedDraft = composer.text
                stashedImages = composer.images
                stashed = true
            }
            editingQueueId = id
            composer.images = []
            composer.text = text
            composer.placeholder = "Edit queued message"
            pill.banner = .editing
            pill.isHidden = false
            if let row = pill.superview?.superview as? PillRow {
                row.syncChrome()
                row.isHidden = row.isEmpty
                row.alpha = row.isEmpty ? 0 : 1
            } else {
                pill.superview?.isHidden = false
            }
            composer.becomeFirstResponder()
        }
    }

    private func restoreStash() {
        guard stashed else { return }
        composer.text = stashedDraft
        composer.images = stashedImages
        stashedImages = []
        stashed = false
    }

    private func endEdit(commit text: String?) {
        editingQueueId = nil
        restoreStash()
        composer.placeholder = shown.placeholder
        Task { await source.finishEdit(text: text) }
        render(animated: true)
    }

    private func applyFrame() {
        let frame = engine.frame()
        list.apply(frame)
        if !reportedOpen, frame.rowCount() > 0 {
            reportedOpen = true
            showTranscriptIfReady()
            offerUnreadJump()
            // Open latency: push → first measured frame on screen.
            let ms = (CACurrentMediaTime() - openedAt) * 1000
            let json = String(format: "{\"openMs\":%.1f,\"rows\":%d,\"layoutPassMs\":%.2f}", ms, frame.rowCount(), Double(frame.buildMicros()) / 1000)
            NSLog("OPEN %@", json)
            if ProcessInfo.processInfo.arguments.contains("-measureopen") {
                let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
                try? json.write(to: docs.appendingPathComponent("open.json"), atomically: true, encoding: .utf8)
            }
        }
    }

    private func setJumpVisible(_ visible: Bool) {
        guard (jump.alpha > 0.5) != visible else { return }
        UIView.animate(withDuration: 0.35, delay: 0, usingSpringWithDamping: 0.8, initialSpringVelocity: 0, options: [.allowUserInteraction, .beginFromCurrentState]) {
            self.jump.alpha = visible ? 1 : 0
            self.jump.transform = visible ? .identity : CGAffineTransform(scaleX: 0.6, y: 0.6)
        }
    }

    // MARK: Jump to first unread (one shot per visit)

    /// With the first rows in: if messages from others arrived since the
    /// last visit and the first of them opened off screen, offer the jump.
    /// Decided once; messages arriving while the chat is open never count.
    private func offerUnreadJump() {
        guard !unreadResolved else { return }
        unreadResolved = true
        guard let unread = source.firstUnread(), unread.count > 0,
              let key = list.rowKey(forEntry: unread.entryId),
              !list.rowTopIsInView(key: key)
        else { return }
        unreadRowKey = key
        unreadJump.count = Int(unread.count)
        unreadJump.isHidden = false
        UIView.animate(withDuration: 0.35, delay: 0, usingSpringWithDamping: 0.8, initialSpringVelocity: 0, options: [.allowUserInteraction, .beginFromCurrentState]) {
            self.unreadJump.alpha = 1
            self.unreadJump.transform = .identity
        }
    }

    private func jumpToFirstUnread() {
        guard let key = unreadRowKey else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        list.scrollToRow(key: key, animated: true)
        dismissUnreadJump()
    }

    private func dismissUnreadJump() {
        guard unreadRowKey != nil else { return }
        unreadRowKey = nil
        UIView.animate(withDuration: 0.25, delay: 0, options: [.beginFromCurrentState, .curveEaseOut]) {
            self.unreadJump.alpha = 0
            self.unreadJump.transform = CGAffineTransform(scaleX: 0.6, y: 0.6)
        } completion: { _ in
            self.unreadJump.isHidden = true
        }
    }

    private var cloudToken: AnyObject?

    private var isCloud: Bool { app.row(chatId)?.isCloud == true }

    /// Out of credits, the chat's Cloud machine can't start or wake.
    private var cloudOutOfCredits: Bool { isCloud && app.cloud.outOfCredits }

    /// A Cloud chat whose send can't land says why instead of a bare "Not
    /// delivered": out of credits, the credits notice already does (the
    /// pill steps aside); a failed machine, the pill names it.
    private func cloudBanner(_ banner: SessionChrome.Banner) -> SessionChrome.Banner {
        guard case .notDelivered = banner, isCloud else { return banner }
        let cloud = app.cloud
        cloud.refreshSessions()
        if cloud.outOfCredits {
            return .none
        }
        if let error = cloud.sessionError(chat: chatId, device: app.row(chatId)?.deviceId) {
            return .failed("Cloud machine: \(error) · Tap to retry")
        }
        return banner
    }

    private func render(animated: Bool) {
        let c = source.chrome
        let old = shown
        shown = c
        refreshHeaderIfNeeded()
        list.uploadProgress = c.uploadProgress
        renderEmptyNotice(c.emptyNotice)
        composer.running = c.running
        composer.canSteer = c.canSteer
        composer.placeholder = c.placeholder
        composer.chips = c.chips
        composer.chipMenus = Dictionary(uniqueKeysWithValues: c.chips.map { chip in
            (chip.id, { [weak self] in self?.source.chipMenu(chip.id) })
        })
        // One banner for both the row's animation and its contents (the
        // Cloud reading may turn a "not delivered" into nothing).
        let banner: SessionChrome.Banner = editingQueueId != nil ? .editing : cloudBanner(c.banner)
        let changes = {
            let asking = c.questions != nil
            self.questions.isHidden = !asking
            self.composer.isHidden = asking
            if let q = c.questions { self.questions.configure(q.items) }
            self.queue.isHidden = c.queue.isEmpty || asking || (self.editingQueueId == nil && ZeronSessionHooks.queueFolded(self.chatId))
            self.queue.configure(c.queue)
            self.pill.isHidden = banner == .none
            if let row = self.pill.superview?.superview as? PillRow {
                row.syncChrome()
                row.isHidden = row.isEmpty
                row.alpha = row.isEmpty ? 0 : 1
            } else {
                self.pill.superview?.isHidden = banner == .none
            }
            self.pill.banner = banner
            self.creditsNotice.isHidden = !self.cloudOutOfCredits
            self.bottom.layoutIfNeeded()
            self.view.layoutIfNeeded()
        }
        let structural = (old.questions == nil) != (c.questions == nil) || old.queue.count != c.queue.count || (old.banner == .none) != (c.banner == .none)
        // Panels materialize when their content appears; a first render (the
        // session reopened with a queue or an open question) shows them at
        // once — they used to stay dematerialized, so the queue "vanished"
        // after navigating away and back.
        if (old.questions == nil) != (c.questions == nil) || !animated {
            questions.setGlassVisible(c.questions != nil, animated: animated)
        }
        if old.queue.isEmpty != c.queue.isEmpty || !animated {
            queue.setGlassVisible(!c.queue.isEmpty, animated: animated)
        }
        if animated, structural {
            UIView.animate(withDuration: 0.38, delay: 0, usingSpringWithDamping: 0.86, initialSpringVelocity: 0, options: [.allowUserInteraction, .beginFromCurrentState], animations: changes)
        } else {
            changes()
        }
    }

    /// Headed by the session's title over "project @ device".
    private func sessionOverflow(title: String, subtitle: String) -> UIDeferredMenuElement {
        // The header wraps: title, then where it runs, on its own line (a
        // menu's subtitle isn't drawn in the header).
        let header = subtitle.isEmpty ? title : "\(title)\n\(subtitle)"
        let menu = UIMenu(title: header, options: .displayInline, children: [UIDeferredMenuElement.uncached { [weak self] done in
            guard let self else { return done([]) }
            if self.isCursorCloud { return done(self.cursorOverflow()) }
            let vm = self.app.session(self.chatId)
            let pinned = vm?.pinned ?? false
            let isSide = self.parentId != nil
            var companionActions: [UIMenuElement] = [
                UIAction(title: "New Side Chat", image: UIImage(systemName: "bubble.left.and.text.bubble.right")) { _ in
                    guard let root = isSide ? self.parentId : self.chatId, let id = self.app.createSideChat(parentId: root) else { return }
                    self.openSideChat(id)
                },
            ]
            if let agent = self.app.client?.agentForChat(chatId: self.chatId) {
                let agentId = agent.id
                let deviceId = agent.deviceId
                companionActions.append(UIAction(
                    title: "Refresh",
                    subtitle: "Keeps memory and tasks, and reads the previous chat",
                    image: UIImage(systemName: "arrow.clockwise")
                ) { _ in
                    AgentRefresh.start(agentId: agentId, deviceId: deviceId, from: self, app: self.app)
                })
                // The coordinator is in no session list to rename it from.
                let name = agent.name
                companionActions.append(UIAction(title: "Rename…", image: UIImage(systemName: "pencil")) { _ in
                    AgentRename.prompt(chatId: self.chatId, name: name, from: self, app: self.app)
                })
            } else {
                companionActions.append(UIAction(title: "Fork Into Side Chat", image: UIImage(systemName: "arrow.triangle.branch")) { _ in self.fork() })
            }
            companionActions.append(UIAction(title: "Terminal", image: UIImage(systemName: "apple.terminal")) { _ in self.openTerminal() })
            let companions = UIMenu(options: .displayInline, children: companionActions)
            done([
                companions,
                UIAction(title: pinned ? "Unpin" : "Pin", image: UIImage(systemName: pinned ? "pin.slash" : "pin")) { _ in self.app.setPinned(self.chatId, !pinned) },
                UIAction(title: "Copy Transcript", image: UIImage(systemName: "doc.on.doc")) { _ in
                    UIPasteboard.general.string = self.engine.frame().plainText()
                },
                UIAction(title: "Archive", image: UIImage(systemName: "archivebox")) { _ in
                    self.app.archive(self.chatId)
                    self.leave()
                },
                UIAction(title: "Delete", image: UIImage(systemName: "trash"), attributes: .destructive) { _ in
                    self.confirmDelete(app: self.app, self.chatId) { self.leave() }
                },
            ] + ZeronSessionHooks.menuItems(self, chatId: self.chatId, app: self.app))
        }])
        return UIDeferredMenuElement.uncached { done in done([menu]) }
    }

    /// The ⋯ menu of a Cursor Cloud session: what has no host to ask is left out.
    private func cursorOverflow() -> [UIMenuElement] {
        var items: [UIMenuElement] = []
        if let url = CursorCloud.url(app.row(chatId)) {
            items.append(UIAction(title: "Open in Cursor", image: UIImage(systemName: "arrow.up.right.square")) { _ in UIApplication.shared.open(url) })
        }
        if let bot = app.bots.first(where: { $0.id == chatId }) {
            items.append(UIAction(title: "Copy Transcript", image: UIImage(systemName: "doc.on.doc")) { [weak self] _ in
                guard let self else { return }
                UIPasteboard.general.string = self.engine.frame().plainText()
            })
            items.append(UIAction(title: "Delete Bot…", image: UIImage(systemName: "trash"), attributes: .destructive) { [weak self] _ in
                guard let self else { return }
                BotsHome.confirmDelete(bot, from: self, app: self.app) { [weak self] deleted in
                    if deleted { self?.leave() }
                }
            })
            return items
        }
        let pinned = app.session(chatId)?.pinned ?? false
        items.append(UIAction(title: pinned ? "Unpin" : "Pin", image: UIImage(systemName: pinned ? "pin.slash" : "pin")) { [weak self] _ in
            guard let self else { return }
            self.app.setPinned(self.chatId, !pinned)
        })
        items.append(UIAction(title: "Copy Transcript", image: UIImage(systemName: "doc.on.doc")) { [weak self] _ in
            guard let self else { return }
            UIPasteboard.general.string = self.engine.frame().plainText()
        })
        items.append(UIAction(title: "Archive", image: UIImage(systemName: "archivebox")) { [weak self] _ in
            guard let self else { return }
            self.app.archive(self.chatId)
            self.leave()
        })
        return items
    }

    private func fork(untilEntryId: String? = nil) {
        guard !forking else { return }
        forking = true
        let app = self.app
        let sourceId = self.chatId
        Toast.show("Forking…", in: view.window)
        Task { @MainActor [weak self] in
            defer { self?.forking = false }
            do {
                let id = try await app.forkSideChat(sourceId: sourceId, untilEntryId: untilEntryId)
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                self?.openSideChat(id)
            } catch {
                Toast.show(CompanionsViewController.forkError(error), in: self?.view.window)
            }
        }
    }

    /// Off this session once it's gone from the list. Beside the iPad
    /// sidebar there's nothing to pop back to.
    private func leave() {
        if isCompanion {
            if let nav = navigationController, nav.viewControllers.count > 1 {
                nav.popViewController(animated: true)
            } else {
                (splitViewController as? SplitRootController)?.closeCompanion(self)
            }
            return
        }
        if let split = splitViewController as? SplitRootController, !split.isCollapsed {
            split.showDraft(prompt: nil, focus: false)
        } else {
            navigationController?.popViewController(animated: true)
        }
    }
}

extension UIViewController {
    /// "Delete session?" — permanent, like the desktop's dialog; a Cloud
    /// session's machine goes with it. `then` runs after the delete.
    func confirmDelete(app: AppModel?, _ id: String, then: @escaping () -> Void) {
        guard let app else { return }
        let row = app.row(id)
        let title = row.map { $0.hasTitle ? $0.title : "New session" } ?? "This session"
        let message = row?.isCloud == true
            ? "\u{201C}\(title)\u{201D} and its Cloud machine will be permanently deleted, with anything not pushed from it. This can\u{2019}t be undone."
            : "\u{201C}\(title)\u{201D} will be permanently deleted. This can\u{2019}t be undone."
        let alert = UIAlertController(title: "Delete session?", message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Delete", style: .destructive) { _ in
            app.delete(id)
            then()
        })
        present(alert, animated: true)
    }

    /// Pins a composer 8pt above the keyboard; at rest it sits on the safe
    /// area, `composerRestGap` up. Returns the rest constraint.
    func pinAboveKeyboard(_ bar: UIView) -> NSLayoutConstraint {
        view.keyboardLayoutGuide.usesBottomSafeArea = false
        let rest = bar.bottomAnchor.constraint(lessThanOrEqualTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -composerRestGap)
        let down = bar.bottomAnchor.constraint(equalTo: view.bottomAnchor)
        down.priority = .defaultLow
        NSLayoutConstraint.activate([
            bar.bottomAnchor.constraint(lessThanOrEqualTo: view.keyboardLayoutGuide.topAnchor, constant: -8),
            rest,
            down,
        ])
        return rest
    }

    /// Beside the sidebar the composer rests centered on the sidebar's
    /// bottom toolbar, as measured: where the system puts that toolbar
    /// differs by device and OS (on the unfolded Duo its buttons sit ~10pt
    /// below the safe area, on iPad on it), so a fixed gap left the two out
    /// of line. Negative sinks the composer into the safe area, as the
    /// toolbar is. On its own (tab shell, sheet, sidebar hidden) 8pt up.
    var composerRestGap: CGFloat {
        guard mainShell == nil, let split = splitViewController as? SplitRootController,
              let window = view.window, let middle = split.sidebarToolbarMidY(in: window)
        else { return 8 }
        let y = view.convert(CGPoint(x: 0, y: middle), from: window).y
        let safeBottom = view.bounds.maxY - view.safeAreaInsets.bottom
        return (safeBottom - y - ComposerBar.restHeight / 2).rounded()
    }
}

/// The session's title. A tap opens the overview.
final class SessionTitleButton: UIButton {
    /// The size the navigation bar last heard about.
    private var announcedSize: CGSize?
    /// Set once `init` has given the button its configuration. Until then
    /// its size can't be asked for: UIKit throws.
    private var isConfigured = false

    override init(frame: CGRect) {
        super.init(frame: frame)
        var c = UIButton.Configuration.plain()
        c.titleAlignment = .center
        c.titleLineBreakMode = .byTruncatingTail
        c.subtitleLineBreakMode = .byTruncatingTail
        c.baseForegroundColor = Palette.text
        c.contentInsets = NSDirectionalEdgeInsets(top: 2, leading: 0, bottom: 2, trailing: 0)
        c.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { incoming in
            var a = incoming
            a.font = Fonts.ui(.sansSemibold, 17)
            return a
        }
        c.subtitleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { incoming in
            var a = incoming
            a.font = Fonts.ui(.sans, 11)
            a.foregroundColor = Palette.secondary
            return a
        }
        configuration = c
        isConfigured = true
        accessibilityIdentifier = "session-title"
    }

    required init?(coder: NSCoder) { fatalError() }

    func set(title: String, subtitle: String, icon: UIImage?) {
        var c = configuration ?? .plain()
        let shown = title.isEmpty ? "Session" : title
        c.title = shown
        c.subtitle = subtitle.isEmpty ? nil : subtitle
        c.image = icon
        c.imagePlacement = .leading
        c.imagePadding = icon == nil ? 0 : 6
        configuration = c
        accessibilityLabel = subtitle.isEmpty ? shown : "\(shown), \(subtitle)"
    }

    override var intrinsicContentSize: CGSize {
        let size = super.intrinsicContentSize
        return CGSize(width: min(max(size.width, 80), 280), height: max(size.height, 44))
    }

    /// Only a size that changed leaves the button. UIKit applies the
    /// configuration again whenever the button moves window or changes state,
    /// and with a subtitle every apply invalidates the size, changed or not.
    /// On iOS 27 the navigation bar answers by rebuilding itself, which moves
    /// the title and applies it again: a layout pass that never ends.
    ///
    /// `UIButton.init(frame:)` invalidates too, while it sets the frame and
    /// before the button has a configuration. That one goes straight through.
    override func invalidateIntrinsicContentSize() {
        guard isConfigured else { return super.invalidateIntrinsicContentSize() }
        let size = intrinsicContentSize
        guard size != announcedSize else { return }
        announcedSize = size
        super.invalidateIntrinsicContentSize()
    }
}

/// "Out of Cloud credits" with its one way forward, above a Cloud chat's
/// composer while the balance is spent. A send nudges it.
final class CloudCreditsNotice: UIView {
    var onAddCredits: (() -> Void)?
    private let glass = Glass.surface()

    override init(frame: CGRect) {
        super.init(frame: frame)
        glass.translatesAutoresizingMaskIntoConstraints = false
        addSubview(glass)
        let icon = UIImageView(image: CloudUI.symbol("exclamationmark.triangle.fill", 13, weight: .semibold))
        icon.tintColor = Palette.danger
        icon.contentMode = .center
        let label = UILabel()
        label.text = "Out of Cloud credits"
        label.font = Fonts.ui(.sansMedium, 14)
        label.textColor = Palette.text
        label.setContentHuggingPriority(UILayoutPriority(1), for: .horizontal)
        var c = UIButton.Configuration.filled()
        c.title = "Add credits"
        c.baseBackgroundColor = Palette.text
        c.baseForegroundColor = Palette.background
        c.cornerStyle = .capsule
        c.contentInsets = NSDirectionalEdgeInsets(top: 6, leading: 12, bottom: 6, trailing: 12)
        c.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { a in
            var a = a
            a.font = Fonts.ui(.sansSemibold, 13)
            return a
        }
        let button = UIButton(configuration: c, primaryAction: UIAction { [weak self] _ in self?.onAddCredits?() })
        button.setContentHuggingPriority(.required, for: .horizontal)
        button.setContentCompressionResistancePriority(.required, for: .horizontal)
        button.accessibilityIdentifier = "add-credits"
        let row = UIStackView(arrangedSubviews: [icon, label, button])
        row.alignment = .center
        row.spacing = 8
        row.translatesAutoresizingMaskIntoConstraints = false
        glass.contentView.addSubview(row)
        NSLayoutConstraint.activate([
            glass.topAnchor.constraint(equalTo: topAnchor),
            glass.bottomAnchor.constraint(equalTo: bottomAnchor),
            glass.leadingAnchor.constraint(equalTo: leadingAnchor),
            glass.trailingAnchor.constraint(equalTo: trailingAnchor),
            row.topAnchor.constraint(equalTo: glass.contentView.topAnchor, constant: 6),
            row.bottomAnchor.constraint(equalTo: glass.contentView.bottomAnchor, constant: -6),
            row.leadingAnchor.constraint(equalTo: glass.contentView.leadingAnchor, constant: 14),
            row.trailingAnchor.constraint(equalTo: glass.contentView.trailingAnchor, constant: -6),
        ])
        accessibilityIdentifier = "cloud-credits-notice"
    }

    required init?(coder: NSCoder) { fatalError() }

    /// A send was refused: a short shake and a warning tap point at it.
    func nudge() {
        UINotificationFeedbackGenerator().notificationOccurred(.warning)
        guard !UIAccessibility.isReduceMotionEnabled else { return }
        let shake = CAKeyframeAnimation(keyPath: "transform.translation.x")
        shake.values = [0, -8, 8, -5, 5, -2, 0]
        shake.duration = 0.4
        layer.add(shake, forKey: "nudge")
    }
}

/// Glass capsule under the bar — "↑ 3 unread" — offered once when a chat
/// reopens with messages from others since the last visit; a tap scrolls to
/// the first of them.
final class UnreadJumpButton: UIButton {
    var count = 0 { didSet { if count != oldValue { update() } } }

    init() {
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        accessibilityIdentifier = "jump-to-unread"
        // Dynamic Type: the title tracks the body size (like the transcript).
        registerForTraitChanges([UITraitPreferredContentSizeCategory.self]) { (self: Self, _) in self.update() }
        update()
    }

    required init?(coder: NSCoder) { fatalError() }

    private func update() {
        var config = UIButton.Configuration.glass()
        config.cornerStyle = .capsule
        let size = UIFontMetrics(forTextStyle: .body).scaledValue(for: 13)
        config.image = UIImage(systemName: "arrow.up", withConfiguration: UIImage.SymbolConfiguration(pointSize: size - 1, weight: .semibold))
        config.imagePadding = 6
        config.baseForegroundColor = Palette.text
        config.attributedTitle = AttributedString("\(count) unread", attributes: AttributeContainer([
            .font: Fonts.ui(.sansMedium, size),
            .foregroundColor: Palette.text,
        ]))
        config.contentInsets = NSDirectionalEdgeInsets(top: 8, leading: 12, bottom: 8, trailing: 14)
        configuration = config
        accessibilityLabel = count == 1 ? "1 unread message, jump to it" : "\(count) unread messages, jump to the first"
    }
}

/// Small glass capsule above the composer: working/elapsed, sending, retry.
final class StatusPill: UIControl {
    var onTap: (() -> Void)?
    var banner: SessionChrome.Banner = .none { didSet { if banner != oldValue { update() } } }
    private let glass = Glass.surface()
    /// No glyph until a banner shows: the pill sits hidden above every
    /// composer, and a spinner in it would keep asking for frames.
    private let grid = StatusGlyph()
    private let label = UILabel()
    private var timer: Timer?

    override init(frame: CGRect) {
        super.init(frame: frame)
        glass.isUserInteractionEnabled = false
        glass.translatesAutoresizingMaskIntoConstraints = false
        addSubview(glass)
        label.font = Fonts.ui(.sansMedium, 13)
        label.textColor = Palette.secondary
        for v in [grid, label] {
            v.translatesAutoresizingMaskIntoConstraints = false
            glass.contentView.addSubview(v)
        }
        NSLayoutConstraint.activate([
            glass.topAnchor.constraint(equalTo: topAnchor),
            glass.bottomAnchor.constraint(equalTo: bottomAnchor),
            glass.leadingAnchor.constraint(equalTo: leadingAnchor),
            glass.trailingAnchor.constraint(equalTo: trailingAnchor),
            heightAnchor.constraint(equalToConstant: 30),
            grid.leadingAnchor.constraint(equalTo: glass.contentView.leadingAnchor, constant: 11),
            grid.centerYAnchor.constraint(equalTo: glass.contentView.centerYAnchor),
            grid.widthAnchor.constraint(equalToConstant: 12),
            grid.heightAnchor.constraint(equalToConstant: 12),
            label.leadingAnchor.constraint(equalTo: grid.trailingAnchor, constant: 8),
            label.trailingAnchor.constraint(equalTo: glass.contentView.trailingAnchor, constant: -12),
            label.centerYAnchor.constraint(equalTo: glass.contentView.centerYAnchor),
        ])
        addAction(UIAction { [weak self] _ in self?.onTap?() }, for: .touchUpInside)
    }

    required init?(coder: NSCoder) { fatalError() }

    private func update() {
        timer?.invalidate()
        timer = nil
        switch banner {
        case .none:
            grid.kind = .none
        case let .working(since, word):
            grid.kind = .trailer
            let render = { [weak self] in
                let secs = since.map { Int(Date().timeIntervalSince($0)) } ?? 0
                self?.label.text = secs > 0 ? "\(word) · \(Self.elapsed(secs))" : "\(word)…"
            }
            render()
            timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { _ in render() }
            timer?.tolerance = 0.2
        case .sending:
            grid.kind = .trailer
            label.text = "Sending to host…"
        case .notDelivered:
            grid.kind = .dot(Palette.danger)
            label.text = "Not delivered · Tap to retry"
        case let .failed(message):
            grid.kind = .dot(Palette.danger)
            label.text = message
        case .editing:
            grid.kind = .dot(StatusTone.input)
            label.text = "Editing queued message · Tap to cancel"
        }
    }

    static func elapsed(_ s: Int) -> String {
        s < 60 ? "\(s)s" : s < 3600 ? "\(s / 60)m \(s % 60)s" : "\(s / 3600)h \(s / 60 % 60)m"
    }

    override func willMove(toWindow newWindow: UIWindow?) {
        super.willMove(toWindow: newWindow)
        if newWindow == nil { timer?.invalidate() } else { update() }
    }
}

/// Unsent composer text per session, kept across navigation and launches.
enum Drafts {
    private static let key = "drafts"

    static func load(_ chatId: String) -> String {
        (UserDefaults.standard.dictionary(forKey: key) as? [String: String])?[chatId] ?? ""
    }

    static func save(_ chatId: String, _ text: String) {
        var all = (UserDefaults.standard.dictionary(forKey: key) as? [String: String]) ?? [:]
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        all[chatId] = trimmed.isEmpty ? nil : text
        UserDefaults.standard.set(all, forKey: key)
    }
}
