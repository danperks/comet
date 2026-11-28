// The chat's workspace as a tree, like the desktop explorer: folders expand
// in place (paged from the host), names carry Git status, the tree follows
// the host's file watch, and search covers names (the host's fuzzy index)
// and contents. Rows offer Add to chat, Copy path, Rename, Move and Delete
// through the host's checked operations; Select acts on several at once.

import UIKit

/// A workspace path the composer can mention.
struct WorkspaceFileRef: Hashable {
    var path: String
    var isDirectory: Bool
}

@MainActor
final class FileBrowserViewController: UIViewController, UICollectionViewDelegate, UISearchResultsUpdating, UISearchBarDelegate {
    struct Header {
        var title: String
        var subtitle: String
        /// The chat's folder on its host (absolute), for Copy Path.
        var rootPath: String?
    }

    private let client: WorkspaceFilesClient?
    private var header: Header
    /// Mentions for the chat's composer (the sheet closes first).
    var onAddToChat: (([WorkspaceFileRef]) -> Void)?

    // MARK: Tree state

    private final class Directory {
        var entries: [WorkspaceEntry] = []
        var nextCursor: String?
        var truncated = false
        var loaded = false
        var loading = false
        var reloadQueued = false
        var error: String?
    }

    private var directories: [String: Directory] = [:]
    private var expanded: Set<String> = []
    private var entryIndex: [String: WorkspaceEntry] = [:]
    private var checkoutId: String?
    private var capabilities = WorkspaceMutationCapabilities()
    private var git = GitDecorations()
    /// Bumped when every listing must be refetched (ignored files toggled,
    /// the checkout changed): replies to older requests are dropped.
    private var generation = 0
    private var includeIgnored = UserDefaults.standard.bool(forKey: "files.showIgnored") {
        didSet { UserDefaults.standard.set(includeIgnored, forKey: "files.showIgnored") }
    }
    private var pendingReveal: String?
    /// What each row's cell last showed (`signature`), to reconfigure only changes.
    private var rowSignatures: [Row: Int] = [:]
    private var busy = false { didSet { updateChrome() } }

    // MARK: Search state

    private enum Scope: Int { case files, contents }
    private var query = ""
    private var scope = Scope.files
    private var searchTask: Task<Void, Never>?
    private var fileHits: [String: WorkspaceFileSearchMatch] = [:]
    private var contentHits: [String: WorkspaceContentMatch] = [:]
    private var searchRows: [Row] = []
    private var searching: Bool { !query.trimmingCharacters(in: .whitespaces).isEmpty }

    // MARK: Watches

    private var watchTask: Task<Void, Never>?
    private var gitTask: Task<Void, Never>?
    private var pendingReloads = Set<String>()
    private var reloadTask: Task<Void, Never>?
    private var suspended = true

    // MARK: Views

    private enum InfoKind: Hashable { case empty, truncated }

    private enum Row: Hashable {
        case entry(String)
        case info(parent: String, text: String, kind: InfoKind)
        case more(String)
        case fileHit(String)
        case contentHit(String)
        case notice(String)
    }

    private var collectionView: UICollectionView!
    private var dataSource: UICollectionViewDiffableDataSource<Int, Row>!
    private let search = UISearchController(searchResultsController: nil)
    private var iconCache: [String: UIImage] = [:]
    private lazy var addItem = UIBarButtonItem(title: "Add to Chat", image: UIImage(systemName: "text.badge.plus"), primaryAction: UIAction { [weak self] _ in self?.addSelectionToChat() })
    private lazy var moveItem = UIBarButtonItem(title: "Move", image: UIImage(systemName: "folder"), primaryAction: UIAction { [weak self] _ in self?.moveSelection() })
    private lazy var deleteItem = UIBarButtonItem(title: "Delete", image: UIImage(systemName: "trash"), primaryAction: UIAction { [weak self] _ in self?.deleteSelection() })

    init(client: WorkspaceFilesClient?, header: Header) {
        self.client = client
        self.header = header
        super.init(nibName: nil, bundle: nil)
        title = header.title
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(header: Header) {
        self.header = header
        title = header.title
        navigationItem.subtitle = header.subtitle
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.subtitle = header.subtitle
        navigationItem.largeTitleDisplayMode = .never

        var config = UICollectionLayoutListConfiguration(appearance: .plain)
        config.backgroundColor = .clear
        config.showsSeparators = false
        config.leadingSwipeActionsConfigurationProvider = { [weak self] path in self?.leadingSwipe(path) }
        config.trailingSwipeActionsConfigurationProvider = { [weak self] path in self?.trailingSwipe(path) }
        collectionView = UICollectionView(frame: view.bounds, collectionViewLayout: UICollectionViewCompositionalLayout.list(using: config))
        collectionView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        collectionView.backgroundColor = .clear
        collectionView.delegate = self
        collectionView.allowsMultipleSelectionDuringEditing = true
        collectionView.keyboardDismissMode = .onDrag
        collectionView.accessibilityIdentifier = "file-tree"
        view.addSubview(collectionView)

        let cell = UICollectionView.CellRegistration<TreeCell, Row> { [weak self] cell, _, row in
            self?.configure(cell, row)
        }
        dataSource = UICollectionViewDiffableDataSource(collectionView: collectionView) { cv, path, row in
            cv.dequeueConfiguredReusableCell(using: cell, for: path, item: row)
        }

        search.searchResultsUpdater = self
        search.obscuresBackgroundDuringPresentation = false
        search.searchBar.delegate = self
        search.searchBar.placeholder = "Search files"
        search.searchBar.scopeButtonTitles = ["Files", "Contents"]
        search.searchBar.autocapitalizationType = .none
        search.searchBar.autocorrectionType = .no
        search.searchBar.searchTextField.accessibilityIdentifier = "file-search"
        navigationItem.searchController = search
        navigationItem.hidesSearchBarWhenScrolling = false
        navigationItem.preferredSearchBarPlacement = .stacked

        navigationItem.leftBarButtonItem = UIBarButtonItem(systemItem: .close, primaryAction: UIAction { [weak self] _ in self?.dismiss(animated: true) })
        updateChrome()
        applySnapshot(animated: false)
    }

    override func setEditing(_ editing: Bool, animated: Bool) {
        super.setEditing(editing, animated: animated)
        collectionView.isEditing = editing
        if !editing { title = header.title }
        updateChrome()
        updateSelectionActions()
    }

    // MARK: Lifecycle (the sheet keeps this controller between openings)

    /// The sheet is showing: follow the host again and catch up on what
    /// changed while it was closed.
    func resume() {
        guard suspended else { return }
        suspended = false
        guard client != nil else { return setNeedsUpdateContentUnavailableConfiguration() }
        if directories[""] == nil {
            load("")
        } else {
            resync()
        }
        startWatching()
        if let client { Task { await client.warmSearch() } }
    }

    /// The sheet closed: stop the host's streams.
    func suspend() {
        suspended = true
        watchTask?.cancel()
        watchTask = nil
        gitTask?.cancel()
        gitTask = nil
    }

    // MARK: Loading

    private func load(_ directory: String, more: Bool = false) {
        guard let client else { return }
        let dir = directories[directory] ?? Directory()
        directories[directory] = dir
        if dir.loading {
            if !more { dir.reloadQueued = true }
            return
        }
        dir.loading = true
        let cursor = more ? dir.nextCursor : nil
        let generation = generation
        let ignored = includeIgnored
        if !dir.loaded { applySnapshot(animated: false) }
        Task { @MainActor [weak self] in
            var result: Result<WorkspaceDirectoryPage, Error>
            do {
                result = .success(try await client.listDirectory(directory, includeIgnored: ignored, cursor: cursor))
            } catch {
                result = .failure(error)
            }
            guard let self, generation == self.generation, self.directories[directory] === dir else { return }
            dir.loading = false
            switch result {
            case let .success(page):
                if let id = page.checkoutId, let known = self.checkoutId, id != known {
                    // Another checkout now answers for this chat (it switched
                    // worktrees): start over from its root.
                    self.checkoutId = id
                    return self.restart()
                }
                self.checkoutId = page.checkoutId ?? self.checkoutId
                self.capabilities = page.mutationCapabilities ?? WorkspaceMutationCapabilities()
                if more {
                    let known = Set(dir.entries.map(\.path))
                    dir.entries += page.entries.filter { !known.contains($0.path) }
                } else {
                    self.forgetMissing(in: directory, keeping: Set(page.entries.map(\.path)))
                    dir.entries = page.entries
                }
                for entry in page.entries { self.entryIndex[entry.path] = entry }
                dir.nextCursor = page.nextCursor
                dir.truncated = page.truncated
                dir.loaded = true
                dir.error = nil
            case let .failure(error):
                dir.error = error.localizedDescription
                if !directory.isEmpty, !dir.loaded {
                    // A folder that never listed stays closed; the next tap retries.
                    let wasOpening = self.expanded.remove(directory) != nil
                    self.directories[directory] = nil
                    if wasOpening {
                        Toast.show("Couldn\u{2019}t open \u{201C}\(WorkspacePath.name(of: directory))\u{201D}: \(error.localizedDescription)", in: self.view.window)
                    }
                }
            }
            self.applySnapshot(animated: true)
            if dir.reloadQueued {
                dir.reloadQueued = false
                self.load(directory)
            }
        }
    }

    /// Children of `directory` that are gone take their subtree's state with them.
    private func forgetMissing(in directory: String, keeping paths: Set<String>) {
        guard let old = directories[directory]?.entries else { return }
        for entry in old where !paths.contains(entry.path) {
            forgetSubtree(entry.path)
            entryIndex[entry.path] = nil
        }
    }

    private func forgetSubtree(_ path: String) {
        for key in directories.keys where WorkspacePath.contains(path, key) && key != "" { directories[key] = nil }
        expanded = expanded.filter { !WorkspacePath.contains(path, $0) }
        for key in entryIndex.keys where key != path && key.hasPrefix(path + "/") { entryIndex[key] = nil }
    }

    /// Refetch what's on screen; cached folders out of sight reload when opened.
    private func resync() {
        let visible = visibleDirectories()
        for (path, dir) in directories where !visible.contains(path) {
            if !dir.loading { directories[path] = nil }
        }
        for path in visible { load(path) }
    }

    private func restart() {
        generation += 1
        directories = [:]
        entryIndex = [:]
        git = GitDecorations()
        load("")
        if !suspended {
            gitTask?.cancel()
            gitTask = nil
            startWatching()
        }
    }

    private func visibleDirectories() -> [String] {
        var out = [""]
        var stack = [""]
        while let dir = stack.popLast() {
            for entry in directories[dir]?.entries ?? [] where entry.isDirectory && expanded.contains(entry.path) {
                out.append(entry.path)
                stack.append(entry.path)
            }
        }
        return out
    }

    // MARK: Watches (WatchWorkspaceFiles, WatchWorkspaceGitStatus)

    private func startWatching() {
        guard let client else { return }
        if watchTask == nil {
            watchTask = Task { @MainActor [weak self] in
                var gap = false
                var attempt = 0
                while !Task.isCancelled {
                    do {
                        let changes = try await client.watchFiles()
                        if gap { self?.resync() }
                        gap = false
                        attempt = 0
                        for try await batch in changes { self?.apply(batch) }
                    } catch let RelayError.rpc(message) where message.hasPrefix("unknown method") {
                        return
                    } catch {}
                    if Task.isCancelled { return }
                    gap = true
                    attempt += 1
                    try? await Task.sleep(for: .seconds(min(30, 1 << min(attempt, 5))))
                }
            }
        }
        if gitTask == nil {
            gitTask = Task { @MainActor [weak self] in
                var attempt = 0
                while !Task.isCancelled {
                    do {
                        let frames = try await client.watchGitStatus()
                        attempt = 0
                        for try await frame in frames { self?.applyGit(frame.status) }
                    } catch let RelayError.rpc(message) where message.hasPrefix("unknown method") {
                        return
                    } catch {}
                    if Task.isCancelled { return }
                    self?.applyGit(nil)
                    attempt += 1
                    try? await Task.sleep(for: .seconds(min(30, 1 << min(attempt, 5))))
                }
            }
        }
    }

    private func applyGit(_ status: CheckoutGitStatus?) {
        let next = status.map(GitDecorations.init) ?? GitDecorations()
        guard next != git else { return }
        git = next
        applySnapshot(animated: false)
    }

    private func apply(_ batch: WorkspaceFileChanges) {
        if batch.resyncRequired { return resync() }
        for change in batch.changes {
            for path in [change.path, change.oldPath].compactMap({ $0 }) {
                if let parent = WorkspacePath.parent(of: path), directories[parent]?.loaded == true {
                    pendingReloads.insert(parent)
                }
            }
            (navigationController?.topViewController as? FilePreviewViewController)?.hostChanged(change)
        }
        guard !pendingReloads.isEmpty, reloadTask == nil else { return }
        reloadTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(150))
            guard let self else { return }
            self.reloadTask = nil
            let dirs = self.pendingReloads
            self.pendingReloads = []
            for dir in dirs where self.directories[dir] != nil { self.load(dir) }
            if self.searching { self.runSearch(debounce: false) }
        }
    }

    // MARK: Rows

    /// Folders open only once listed; until then their row shows a spinner.
    private func treeRows() -> [Row] {
        var rows: [Row] = []
        func walk(_ path: String) {
            guard let dir = directories[path], dir.loaded else { return }
            if dir.entries.isEmpty && path != "" {
                rows.append(.info(parent: path, text: "Empty folder", kind: .empty))
            }
            for entry in dir.entries {
                rows.append(.entry(entry.path))
                if entry.isDirectory, expanded.contains(entry.path) { walk(entry.path) }
            }
            if dir.nextCursor != nil {
                rows.append(.more(path))
            } else if dir.truncated {
                rows.append(.info(parent: path, text: "Folder too large to list completely", kind: .truncated))
            }
        }
        guard directories[""]?.loaded == true else { return [] }
        walk("")
        return rows
    }

    private func applySnapshot(animated: Bool) {
        guard dataSource != nil else { return }
        let rows = searching ? searchRows : treeRows()
        // Reconfigure only rows whose look changed: the rest keep their cells
        // (and disclosure state) untouched.
        let signatures = Dictionary(rows.map { ($0, signature($0)) }, uniquingKeysWith: { a, _ in a })
        var snapshot = NSDiffableDataSourceSnapshot<Int, Row>()
        snapshot.appendSections([0])
        snapshot.appendItems(rows)
        snapshot.reconfigureItems(rows.filter { row in rowSignatures[row].map { $0 != signatures[row] } ?? false })
        rowSignatures = signatures
        dataSource.apply(snapshot, animatingDifferences: animated && view.window != nil)
        setNeedsUpdateContentUnavailableConfiguration()
        // Expanded folders whose listing went away (a refresh, a move) load again.
        if !searching {
            for path in visibleDirectories() where directories[path] == nil { load(path) }
        }
        revealIfReady()
        updateSelectionActions()
    }

    /// Everything a row's cell shows.
    private func signature(_ row: Row) -> Int {
        var h = Hasher()
        h.combine(row)
        switch row {
        case let .entry(path):
            if let entry = entryIndex[path] {
                h.combine(entry)
                h.combine(git.decoration(for: entry))
                h.combine(disclosure(entry))
            }
        case let .fileHit(path):
            h.combine(fileHits[path])
            h.combine(git.files[path])
            h.combine(git.directories[path])
        case let .contentHit(key):
            h.combine(contentHits[key])
        case .info, .more, .notice:
            break
        }
        return h.finalize()
    }

    private func disclosure(_ entry: WorkspaceEntry) -> DisclosureView.State {
        guard entry.isDirectory else { return .none }
        guard expanded.contains(entry.path) else { return .closed }
        return directories[entry.path]?.loaded == true ? .open : .loading
    }

    private func depth(_ path: String) -> Int {
        path.isEmpty ? 0 : path.split(separator: "/").count
    }

    private func icon(_ path: String, directory: Bool) -> UIImage? {
        let name = workspaceIconAsset(path: path, isDirectory: directory)
        if let hit = iconCache[name] { return hit }
        let image = UIImage(named: name)
        iconCache[name] = image
        return image
    }

    private func color(_ decoration: GitDecoration) -> UIColor {
        switch decoration {
        case .untracked, .added: Palette.success
        case .modified: Palette.warning
        case .renamed: Palette.accent
        case .deleted, .conflict: Palette.danger
        }
    }

    private func configure(_ cell: TreeCell, _ row: Row) {
        // Animate the disclosure only when this cell already showed this row.
        let inPlace = cell.shownRow == row
        cell.shownRow = row
        var disclosure = DisclosureView.State.none
        var bg = UIBackgroundConfiguration.listCell()
        bg.backgroundColor = .clear
        cell.backgroundConfiguration = bg
        cell.accessibilityIdentifier = nil
        cell.accessibilityLabel = nil
        var c = UIListContentConfiguration.cell()
        c.directionalLayoutMargins.top = 9
        c.directionalLayoutMargins.bottom = 9
        c.imageToTextPadding = 8
        c.imageProperties.maximumSize = CGSize(width: 18, height: 18)
        c.imageProperties.reservedLayoutSize = CGSize(width: 18, height: 18)
        c.textProperties.font = Fonts.ui(.sans, 15)
        c.textProperties.color = Palette.text
        c.textProperties.numberOfLines = 1
        c.textProperties.lineBreakMode = .byTruncatingMiddle
        c.secondaryTextProperties.font = Fonts.ui(.sans, 12)
        c.secondaryTextProperties.color = Palette.tertiary
        c.secondaryTextProperties.numberOfLines = 1
        c.secondaryTextProperties.lineBreakMode = .byTruncatingHead
        var accessories: [UICellAccessory] = []
        var indent = 0
        switch row {
        case let .entry(path):
            guard let entry = entryIndex[path] else { break }
            let decoration = git.decoration(for: entry)
            indent = depth(path) - 1
            c.text = entry.name
            c.image = icon(entry.path, directory: entry.isDirectory)
            c.textProperties.color = decoration.map(color) ?? (entry.ignored ? Palette.tertiary : Palette.text)
            disclosure = self.disclosure(entry)
            if entry.kind == .symlink {
                accessories.append(.customView(configuration: .init(customView: cell.link, placement: .trailing(displayed: .always))))
            }
            if let decoration {
                accessories.append(.label(text: decoration.letter, displayed: .always, options: .init(tintColor: color(decoration), font: Fonts.ui(.monoMedium, 12))))
            }
            accessories.append(.multiselect(displayed: .whenEditing))
            cell.accessibilityIdentifier = "file-row-\(path)"
            cell.accessibilityLabel = entry.name + (entry.isDirectory ? ", folder, " + (disclosure == .open ? "expanded" : disclosure == .loading ? "loading" : "collapsed") : "")
        case let .info(parent, text, _):
            indent = depth(parent)
            c.text = text
            c.textProperties.font = Fonts.ui(.sans, 13)
            c.textProperties.color = Palette.tertiary
            c.textProperties.numberOfLines = 2
        case let .more(parent):
            indent = depth(parent)
            c.text = "Show more"
            c.textProperties.font = Fonts.ui(.sansMedium, 14)
            c.textProperties.color = Palette.accent
        case let .fileHit(path):
            guard let hit = fileHits[path] else { break }
            indent = 0
            c.text = hit.name
            c.secondaryText = WorkspacePath.parent(of: hit.path).flatMap { $0.isEmpty ? nil : $0 }
            c.image = icon(hit.path, directory: hit.kind == .directory)
            if let decoration = hit.kind == .directory ? git.directories[hit.path] : git.files[hit.path] {
                c.textProperties.color = color(decoration)
                accessories.append(.label(text: decoration.letter, displayed: .always, options: .init(tintColor: color(decoration), font: Fonts.ui(.monoMedium, 12))))
            }
            cell.accessibilityIdentifier = "file-hit-\(path)"
        case let .contentHit(key):
            guard let hit = contentHits[key] else { break }
            indent = 0
            c.attributedText = highlighted(hit)
            c.textProperties.numberOfLines = 2
            c.secondaryText = "\(hit.path):\(hit.line)"
            c.image = icon(hit.path, directory: false)
            cell.accessibilityIdentifier = "content-hit-\(hit.path):\(hit.line)"
        case let .notice(text):
            indent = 0
            c.text = text
            c.textProperties.font = Fonts.ui(.sans, 13)
            c.textProperties.color = Palette.tertiary
            c.textProperties.alignment = .center
        }
        cell.disclosure.set(disclosure, animated: inPlace)
        switch row {
        case .entry, .info, .more:
            // Tree rows reserve the disclosure slot so names line up.
            accessories.insert(.customView(configuration: .init(customView: cell.disclosure, placement: .leading(displayed: .always), reservedLayoutWidth: .custom(14), maintainsFixedSize: true)), at: 0)
        default:
            break
        }
        if indent > 0 {
            // Explicit: list cells here don't apply `indentationLevel`.
            accessories.insert(.customView(configuration: .init(customView: cell.indentSpacer, placement: .leading(displayed: .always), reservedLayoutWidth: .custom(CGFloat(indent) * 16), maintainsFixedSize: true)), at: 0)
        }
        cell.contentConfiguration = c
        cell.accessories = accessories
    }

    /// A tree cell owns its accessory views for life, so reconfiguring a row
    /// updates them in place instead of swapping (and re-animating) them.
    private final class TreeCell: UICollectionViewListCell {
        let disclosure = DisclosureView()
        let indentSpacer = UIView()
        let link: UIImageView = {
            let v = UIImageView(image: UIImage(systemName: "arrow.turn.up.right", withConfiguration: UIImage.SymbolConfiguration(pointSize: 11, weight: .medium)))
            v.tintColor = Palette.tertiary
            return v
        }()
        var shownRow: Row?

        override func prepareForReuse() {
            super.prepareForReuse()
            shownRow = nil
        }
    }

    private func highlighted(_ hit: WorkspaceContentMatch) -> NSAttributedString {
        let text = NSMutableAttributedString(string: hit.preview, attributes: [.font: Fonts.ui(.mono, 13), .foregroundColor: Palette.secondary])
        let utf8 = hit.preview.utf8
        for range in hit.ranges where range.count == 2 {
            guard let a = utf8.index(utf8.startIndex, offsetBy: Int(range[0]), limitedBy: utf8.endIndex),
                  let b = utf8.index(utf8.startIndex, offsetBy: Int(range[1]), limitedBy: utf8.endIndex), a <= b
            else { continue }
            text.addAttributes([.foregroundColor: Palette.text, .backgroundColor: Palette.accentSoft, .font: Fonts.ui(.monoSemibold, 13)],
                               range: NSRange(a..<b, in: hit.preview))
        }
        return text
    }

    // MARK: Empty / unavailable

    override func updateContentUnavailableConfiguration(using state: UIContentUnavailableConfigurationState) {
        guard client != nil else {
            var c = UIContentUnavailableConfiguration.empty()
            c.image = UIImage(systemName: "folder.badge.questionmark")
            c.text = "Files unavailable"
            c.secondaryText = "This chat's device can't be reached for files right now."
            contentUnavailableConfiguration = c
            return
        }
        if searching {
            contentUnavailableConfiguration = nil
            return
        }
        let root = directories[""]
        if root?.loaded == true {
            if root?.entries.isEmpty == true {
                var c = UIContentUnavailableConfiguration.empty()
                c.image = UIImage(systemName: "folder")
                c.text = "Empty folder"
                contentUnavailableConfiguration = c
            } else {
                contentUnavailableConfiguration = nil
            }
        } else if let error = root?.error {
            var c = UIContentUnavailableConfiguration.empty()
            c.image = UIImage(systemName: "exclamationmark.triangle")
            c.text = "Couldn't load files"
            c.secondaryText = error
            var retry = UIButton.Configuration.bordered()
            retry.title = "Try Again"
            c.button = retry
            c.buttonProperties.primaryAction = UIAction { [weak self] _ in self?.load("") }
            contentUnavailableConfiguration = c
        } else {
            var c = UIContentUnavailableConfiguration.loading()
            c.text = "Loading files…"
            contentUnavailableConfiguration = c
        }
    }

    // MARK: Chrome

    private func updateChrome() {
        guard isViewLoaded else { return }
        if isEditing {
            navigationItem.rightBarButtonItems = [UIBarButtonItem(systemItem: .done, primaryAction: UIAction { [weak self] _ in self?.setEditing(false, animated: true) })]
            toolbarItems = [addItem, .flexibleSpace(), moveItem, .flexibleSpace(), deleteItem]
        } else {
            let more = UIBarButtonItem(image: UIImage(systemName: "ellipsis"), menu: rootMenu())
            more.accessibilityIdentifier = "files-menu"
            more.accessibilityLabel = "File options"
            var items = [more]
            if busy {
                let spinner = UIActivityIndicatorView(style: .medium)
                spinner.startAnimating()
                items.append(UIBarButtonItem(customView: spinner))
            }
            navigationItem.rightBarButtonItems = items
            toolbarItems = []
        }
        navigationController?.setToolbarHidden(!isEditing, animated: true)
    }

    private func rootMenu() -> UIMenu {
        UIMenu(children: [UIDeferredMenuElement.uncached { [weak self] done in
            guard let self else { return done([]) }
            var items: [UIMenuElement] = []
            if self.client != nil {
                items.append(UIAction(title: "Select", image: UIImage(systemName: "checkmark.circle")) { [weak self] _ in self?.setEditing(true, animated: true) })
                items.append(UIAction(title: "Show Ignored Files", image: UIImage(systemName: "eye"), state: self.includeIgnored ? .on : .off) { [weak self] _ in
                    guard let self else { return }
                    self.includeIgnored.toggle()
                    self.restart()
                    if self.searching { self.runSearch(debounce: false) }
                })
                items.append(UIAction(title: "Collapse All", image: UIImage(systemName: "rectangle.compress.vertical")) { [weak self] _ in
                    self?.expanded = []
                    self?.applySnapshot(animated: true)
                })
                items.append(UIAction(title: "Refresh", image: UIImage(systemName: "arrow.clockwise")) { [weak self] _ in self?.resync() })
            }
            if let root = self.header.rootPath {
                items.append(UIAction(title: "Copy Folder Path", image: UIImage(systemName: "doc.on.doc")) { [weak self] _ in
                    self?.copy(root, label: "Copied path")
                })
            }
            done(items)
        }])
    }

    // MARK: Selection & taps

    func collectionView(_ collectionView: UICollectionView, shouldSelectItemAt indexPath: IndexPath) -> Bool {
        guard isEditing else { return true }
        if case .entry = dataSource.itemIdentifier(for: indexPath) { return true }
        return false
    }

    func collectionView(_ collectionView: UICollectionView, didDeselectItemAt indexPath: IndexPath) {
        updateSelectionActions()
    }

    func collectionView(_ collectionView: UICollectionView, didSelectItemAt indexPath: IndexPath) {
        if isEditing { return updateSelectionActions() }
        collectionView.deselectItem(at: indexPath, animated: true)
        guard let row = dataSource.itemIdentifier(for: indexPath) else { return }
        switch row {
        case let .entry(path):
            guard let entry = entryIndex[path] else { return }
            if entry.isDirectory { toggle(path) } else { open(path) }
        case .info:
            break
        case let .more(parent):
            load(parent, more: true)
        case let .fileHit(path):
            guard let hit = fileHits[path] else { return }
            if hit.kind == .directory { reveal(path) } else { open(path) }
        case let .contentHit(key):
            guard let hit = contentHits[key] else { return }
            open(hit.path, line: Int(hit.line))
        case .notice:
            break
        }
    }

    /// An unlisted folder shows a spinner and opens once its listing lands;
    /// tapping it again meanwhile cancels the open (the listing still caches).
    private func toggle(_ path: String) {
        UISelectionFeedbackGenerator().selectionChanged()
        if expanded.contains(path) {
            expanded.remove(path)
        } else {
            expanded.insert(path)
            if directories[path]?.loaded != true { load(path) }
        }
        applySnapshot(animated: true)
    }

    private func open(_ path: String, line: Int? = nil) {
        guard let client else { return }
        let preview = FilePreviewViewController(client: client, path: path, checkoutId: checkoutId, rootPath: header.rootPath, line: line)
        preview.onAddToChat = { [weak self] ref in self?.onAddToChat?([ref]) }
        navigationController?.pushViewController(preview, animated: true)
    }

    private func selectedEntries() -> [WorkspaceEntry] {
        (collectionView.indexPathsForSelectedItems ?? [])
            .sorted()
            .compactMap { dataSource.itemIdentifier(for: $0) }
            .compactMap { row -> WorkspaceEntry? in
                if case let .entry(path) = row { return entryIndex[path] }
                return nil
            }
    }

    private func updateSelectionActions() {
        guard isEditing else { return }
        let selected = WorkspacePath.roots(selectedEntries())
        addItem.isEnabled = !selected.isEmpty
        moveItem.isEnabled = !selected.isEmpty && selected.allSatisfy(canMove)
        deleteItem.isEnabled = !selected.isEmpty && selected.allSatisfy(canDelete)
        title = selected.isEmpty ? "Select Items" : "\(selected.count) Selected"
    }

    // MARK: Search (SearchWorkspaceFiles, SearchWorkspaceContent)

    func updateSearchResults(for searchController: UISearchController) {
        let text = searchController.searchBar.text ?? ""
        guard text != query else { return }
        query = text
        runSearch(debounce: true)
    }

    func searchBar(_ searchBar: UISearchBar, selectedScopeButtonIndexDidChange selectedScope: Int) {
        scope = Scope(rawValue: selectedScope) ?? .files
        searchBar.placeholder = scope == .files ? "Search files" : "Search in files"
        runSearch(debounce: false)
    }

    func searchBarCancelButtonClicked(_ searchBar: UISearchBar) {
        query = ""
        runSearch(debounce: false)
    }

    private func runSearch(debounce: Bool) {
        searchTask?.cancel()
        if isEditing { setEditing(false, animated: true) }
        if !searching {
            searchRows = []
            fileHits = [:]
            contentHits = [:]
            return applySnapshot(animated: true)
        }
        guard let client else { return }
        let q = query.trimmingCharacters(in: .whitespaces)
        let scope = scope
        let ignored = includeIgnored
        if searchRows.isEmpty {
            searchRows = [.notice("Searching…")]
            applySnapshot(animated: false)
        }
        searchTask = Task { @MainActor [weak self] in
            if debounce { try? await Task.sleep(for: .milliseconds(180)) }
            guard !Task.isCancelled else { return }
            do {
                switch scope {
                case .files:
                    let hits = try await client.search(q, includeIgnored: ignored)
                    guard let self, !Task.isCancelled, self.query.trimmingCharacters(in: .whitespaces) == q else { return }
                    self.fileHits = Dictionary(hits.map { ($0.path, $0) }, uniquingKeysWith: { a, _ in a })
                    self.searchRows = hits.isEmpty ? [.notice("No matching files")] : hits.map { .fileHit($0.path) }
                case .contents:
                    let result = try await client.searchContent(q)
                    guard let self, !Task.isCancelled, self.query.trimmingCharacters(in: .whitespaces) == q else { return }
                    var hits: [String: WorkspaceContentMatch] = [:]
                    var rows: [Row] = []
                    for match in result.matches {
                        let key = "\(match.path)\u{0}\(match.line)\u{0}\(match.column)"
                        guard hits[key] == nil else { continue }
                        hits[key] = match
                        rows.append(.contentHit(key))
                    }
                    if rows.isEmpty { rows = [.notice(result.indexing ? "Indexing… no matches yet" : "No matches")] }
                    if result.indexing, !rows.isEmpty, case .contentHit = rows[0] { rows.append(.notice("Still indexing — results may be incomplete")) }
                    if result.truncated { rows.append(.notice("More matches — refine the search")) }
                    self.contentHits = hits
                    self.searchRows = rows
                }
            } catch {
                guard let self, !Task.isCancelled else { return }
                self.searchRows = [.notice(error.localizedDescription)]
            }
            self?.applySnapshot(animated: false)
        }
    }

    /// Open every ancestor and scroll to `path` once it's listed.
    private func reveal(_ path: String) {
        search.isActive = false
        query = ""
        searchRows = []
        var parent = WorkspacePath.parent(of: path)
        while let dir = parent, !dir.isEmpty {
            expanded.insert(dir)
            parent = WorkspacePath.parent(of: dir)
        }
        if entryIndex[path]?.isDirectory == true { expanded.insert(path) }
        pendingReveal = path
        applySnapshot(animated: true)
    }

    private func revealIfReady() {
        guard let path = pendingReveal, !searching, let index = dataSource.indexPath(for: .entry(path)) else { return }
        pendingReveal = nil
        collectionView.scrollToItem(at: index, at: .centeredVertically, animated: true)
        if let cell = collectionView.cellForItem(at: index) {
            flash(cell)
        } else {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
                guard let self, let index = self.dataSource.indexPath(for: .entry(path)), let cell = self.collectionView.cellForItem(at: index) else { return }
                self.flash(cell)
            }
        }
    }

    private func flash(_ cell: UICollectionViewCell) {
        var bg = UIBackgroundConfiguration.listCell()
        bg.backgroundColor = Palette.accentSoft
        bg.cornerRadius = 8
        (cell as? UICollectionViewListCell)?.backgroundConfiguration = bg
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [weak cell] in
            var clear = UIBackgroundConfiguration.listCell()
            clear.backgroundColor = .clear
            UIView.animate(withDuration: 0.3) { (cell as? UICollectionViewListCell)?.backgroundConfiguration = clear }
        }
    }

    // MARK: Context menus & swipes

    private func entries(at indexPaths: [IndexPath]) -> [WorkspaceEntry] {
        indexPaths.sorted().compactMap { dataSource.itemIdentifier(for: $0) }.compactMap { row in
            switch row {
            case let .entry(path): return entryIndex[path]
            case let .fileHit(path):
                // Search hits carry no revision: actions that need one stay off.
                if let known = entryIndex[path] { return known }
                guard let hit = fileHits[path] else { return nil }
                return WorkspaceEntry(path: hit.path, name: hit.name, kind: hit.kind, ignored: false, readOnly: true)
            case let .contentHit(key):
                guard let hit = contentHits[key] else { return nil }
                return entryIndex[hit.path] ?? WorkspaceEntry(path: hit.path, name: WorkspacePath.name(of: hit.path), kind: .file, ignored: false, readOnly: true)
            default: return nil
            }
        }
    }

    func collectionView(_ collectionView: UICollectionView, contextMenuConfigurationForItemsAt indexPaths: [IndexPath], point: CGPoint) -> UIContextMenuConfiguration? {
        let targets = entries(at: indexPaths)
        guard !targets.isEmpty else { return nil }
        let fromSearch = searching
        return UIContextMenuConfiguration(identifier: nil, previewProvider: nil) { [weak self] _ in
            self?.menu(for: targets, fromSearch: fromSearch)
        }
    }

    private func menu(for targets: [WorkspaceEntry], fromSearch: Bool) -> UIMenu {
        let roots = WorkspacePath.roots(targets)
        let many = roots.count > 1
        var open: [UIMenuElement] = []
        if !many, let entry = roots.first {
            if entry.isDirectory {
                if fromSearch {
                    open.append(UIAction(title: "Reveal in Files", image: UIImage(systemName: "folder")) { [weak self] _ in self?.reveal(entry.path) })
                }
            } else {
                open.append(UIAction(title: "Open", image: UIImage(systemName: "doc.text")) { [weak self] _ in self?.open(entry.path) })
                if fromSearch {
                    open.append(UIAction(title: "Reveal in Files", image: UIImage(systemName: "folder")) { [weak self] _ in self?.reveal(entry.path) })
                }
            }
        }
        var share: [UIMenuElement] = [
            UIAction(title: many ? "Add \(roots.count) Items to Chat" : "Add to Chat", image: UIImage(systemName: "text.badge.plus")) { [weak self] _ in
                self?.onAddToChat?(roots.map { WorkspaceFileRef(path: $0.path, isDirectory: $0.isDirectory) })
            },
        ]
        if let root = header.rootPath {
            share.append(UIAction(title: many ? "Copy Paths" : "Copy Path", image: UIImage(systemName: "doc.on.doc")) { [weak self] _ in
                self?.copy(roots.map { WorkspacePath.join(root, $0.path) }.joined(separator: "\n"), label: many ? "Copied paths" : "Copied path")
            })
        }
        share.append(UIAction(title: many ? "Copy Relative Paths" : "Copy Relative Path", image: UIImage(systemName: "text.document")) { [weak self] _ in
            self?.copy(roots.map(\.path).joined(separator: "\n"), label: many ? "Copied paths" : "Copied path")
        })
        var change: [UIMenuElement] = []
        if !many, let entry = roots.first, canMove(entry) {
            change.append(UIAction(title: "Rename…", image: UIImage(systemName: "pencil")) { [weak self] _ in self?.rename(entry) })
        }
        if roots.allSatisfy(canMove) {
            change.append(UIAction(title: many ? "Move \(roots.count) Items…" : "Move…", image: UIImage(systemName: "folder")) { [weak self] _ in self?.pickDestination(for: roots) })
        }
        if roots.allSatisfy(canDelete) {
            change.append(UIAction(title: many ? "Delete \(roots.count) Items…" : "Delete…", image: UIImage(systemName: "trash"), attributes: .destructive) { [weak self] _ in self?.confirmDelete(roots) })
        }
        let menuTitle = many ? "\(roots.count) items" : (roots.first.map { info($0) } ?? "")
        return UIMenu(title: menuTitle, children: [
            UIMenu(options: .displayInline, children: open),
            UIMenu(options: .displayInline, children: share),
            UIMenu(options: .displayInline, children: change),
        ].filter { !$0.children.isEmpty })
    }

    private func info(_ entry: WorkspaceEntry) -> String {
        var parts = [entry.path]
        if !entry.isDirectory, let size = entry.size { parts.append(size.byteLabel) }
        if entry.ignored { parts.append("ignored") }
        return parts.joined(separator: " · ")
    }

    private func leadingSwipe(_ indexPath: IndexPath) -> UISwipeActionsConfiguration? {
        guard !isEditing, let entry = entries(at: [indexPath]).first else { return nil }
        let add = UIContextualAction(style: .normal, title: "Add to Chat") { [weak self] _, _, done in
            self?.onAddToChat?([WorkspaceFileRef(path: entry.path, isDirectory: entry.isDirectory)])
            done(true)
        }
        add.image = UIImage(systemName: "text.badge.plus")
        add.backgroundColor = Palette.accent
        return UISwipeActionsConfiguration(actions: [add])
    }

    private func trailingSwipe(_ indexPath: IndexPath) -> UISwipeActionsConfiguration? {
        guard !isEditing, !searching, let entry = entries(at: [indexPath]).first else { return nil }
        var actions: [UIContextualAction] = []
        if canDelete(entry) {
            let delete = UIContextualAction(style: .destructive, title: "Delete") { [weak self] _, _, done in
                self?.confirmDelete([entry])
                done(false)
            }
            delete.image = UIImage(systemName: "trash")
            actions.append(delete)
        }
        if canMove(entry) {
            let rename = UIContextualAction(style: .normal, title: "Rename") { [weak self] _, _, done in
                self?.rename(entry)
                done(true)
            }
            rename.image = UIImage(systemName: "pencil")
            rename.backgroundColor = Palette.secondary
            actions.append(rename)
        }
        return actions.isEmpty ? nil : UISwipeActionsConfiguration(actions: actions)
    }

    // MARK: Mutations (MoveWorkspaceEntry, DeleteWorkspaceEntry)

    private func canMove(_ entry: WorkspaceEntry) -> Bool {
        capabilities.moveEntry && checkoutId != nil && entry.kind != .symlink && entry.mutationRevision != nil && !busy
    }

    private func canDelete(_ entry: WorkspaceEntry) -> Bool {
        capabilities.deleteEntry && checkoutId != nil && entry.kind != .symlink && entry.mutationRevision != nil && !busy
    }

    private func rename(_ entry: WorkspaceEntry) {
        let alert = UIAlertController(title: entry.isDirectory ? "Rename Folder" : "Rename File", message: nil, preferredStyle: .alert)
        alert.addTextField { field in
            field.text = entry.name
            field.autocapitalizationType = .none
            field.autocorrectionType = .no
            field.clearButtonMode = .whileEditing
            field.accessibilityIdentifier = "rename-field"
            DispatchQueue.main.async {
                // Select the name, leaving the extension, as Finder does.
                let stem = (entry.name as NSString).deletingPathExtension
                let length = entry.isDirectory || stem.isEmpty ? entry.name.utf16.count : stem.utf16.count
                if let start = field.position(from: field.beginningOfDocument, offset: 0),
                   let end = field.position(from: start, offset: length) {
                    field.selectedTextRange = field.textRange(from: start, to: end)
                }
            }
        }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Rename", style: .default) { [weak self, weak alert] _ in
            guard let self, let name = alert?.textFields?.first?.text?.trimmingCharacters(in: .whitespacesAndNewlines) else { return }
            guard name != entry.name else { return }
            guard !name.isEmpty, !name.contains("/"), name != ".", name != ".." else {
                return self.fail("That name isn't allowed.")
            }
            let destination = WorkspacePath.join(WorkspacePath.parent(of: entry.path) ?? "", name)
            self.perform(moves: [(entry, destination)])
        })
        present(alert, animated: true)
    }

    private func pickDestination(for roots: [WorkspaceEntry]) {
        guard let client else { return }
        let picker = FolderPickerViewController(client: client, directory: "", rootTitle: header.title, includeIgnored: includeIgnored, moving: roots) { [weak self] target in
            guard let self else { return }
            let moves = roots.filter { WorkspacePath.parent(of: $0.path) != target }.map { ($0, WorkspacePath.join(target, $0.name)) }
            let names = moves.map { $0.1 }
            guard Set(names).count == names.count else {
                return self.fail("Two of these items have the same name, so they can't both move there.")
            }
            self.perform(moves: moves)
        }
        let nav = UINavigationController(rootViewController: picker)
        nav.isToolbarHidden = false
        present(nav, animated: true)
    }

    private func confirmDelete(_ roots: [WorkspaceEntry]) {
        let title: String
        let message: String
        if roots.count == 1, let entry = roots.first {
            title = "Delete \u{201C}\(entry.name)\u{201D}?"
            message = entry.isDirectory
                ? "This folder and everything in it will be permanently deleted from the device. This can\u{2019}t be undone."
                : "This file will be permanently deleted from the device. This can\u{2019}t be undone."
        } else {
            title = "Delete \(roots.count) items?"
            message = "These items, and the contents of any folders, will be permanently deleted from the device. This can\u{2019}t be undone."
        }
        let alert = UIAlertController(title: title, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Delete", style: .destructive) { [weak self] _ in self?.perform(deletes: roots) })
        present(alert, animated: true)
    }

    /// One request per entry, in order; the first failure stops the queue
    /// and says how many were already done (they aren't rolled back).
    private func perform(moves: [(WorkspaceEntry, String)]) {
        guard let client, let checkoutId, !moves.isEmpty else { return }
        busy = true
        Task { @MainActor [weak self] in
            var done = 0
            for (entry, destination) in moves {
                do {
                    switch try await client.move(entry, to: destination, checkoutId: checkoutId) {
                    case .applied:
                        done += 1
                        self?.moved(entry.path, to: destination)
                    case let .rejected(reason, message):
                        self?.rejected(reason: reason, message: message, done: done, of: moves.count, verb: "moved", paths: [entry.path, destination])
                        self?.busy = false
                        return
                    }
                } catch {
                    self?.rejected(reason: "", message: error.localizedDescription, done: done, of: moves.count, verb: "moved", paths: [entry.path, destination])
                    self?.busy = false
                    return
                }
            }
            self?.busy = false
            if self?.isEditing == true { self?.setEditing(false, animated: true) }
            UINotificationFeedbackGenerator().notificationOccurred(.success)
        }
    }

    private func perform(deletes roots: [WorkspaceEntry]) {
        guard let client, let checkoutId, !roots.isEmpty else { return }
        busy = true
        Task { @MainActor [weak self] in
            var done = 0
            for entry in roots {
                do {
                    switch try await client.delete(entry, checkoutId: checkoutId) {
                    case .applied:
                        done += 1
                        self?.deleted(entry.path)
                    case let .rejected(reason, message):
                        self?.rejected(reason: reason, message: message, done: done, of: roots.count, verb: "deleted", paths: [entry.path])
                        self?.busy = false
                        return
                    }
                } catch {
                    self?.rejected(reason: "", message: error.localizedDescription, done: done, of: roots.count, verb: "deleted", paths: [entry.path])
                    self?.busy = false
                    return
                }
            }
            self?.busy = false
            if self?.isEditing == true { self?.setEditing(false, animated: true) }
            UINotificationFeedbackGenerator().notificationOccurred(.success)
        }
    }

    /// Open folders follow the entry to its new place; both parents refresh.
    private func moved(_ source: String, to destination: String) {
        expanded = Set(expanded.map { path in
            WorkspacePath.contains(source, path) ? destination + path.dropFirst(source.count) : path
        })
        for key in directories.keys where key != "" && WorkspacePath.contains(source, key) { directories[key] = nil }
        for path in [source, destination] {
            if let parent = WorkspacePath.parent(of: path), directories[parent] != nil { load(parent) }
        }
        (navigationController?.viewControllers.compactMap { $0 as? FilePreviewViewController })?.forEach { $0.entryMoved(from: source, to: destination) }
    }

    private func deleted(_ path: String) {
        forgetSubtree(path)
        if let parent = WorkspacePath.parent(of: path), directories[parent] != nil { load(parent) }
    }

    private func rejected(reason: String, message: String, done: Int, of total: Int, verb: String, paths: [String]) {
        if ["sourceChanged", "workspaceChanged", "sourceMissing", "partialFailure", "destinationExists"].contains(reason) {
            for path in paths {
                if let parent = WorkspacePath.parent(of: path), directories[parent] != nil { load(parent) }
            }
        }
        var text = reason.isEmpty ? message : WorkspaceMutationOutcome.message(reason: reason, fallback: message)
        if total > 1 {
            text = "\(done) of \(total) items were \(verb) before this one failed. " + text
        }
        fail(text)
    }

    private func fail(_ message: String) {
        UINotificationFeedbackGenerator().notificationOccurred(.error)
        let alert = UIAlertController(title: "Couldn\u{2019}t Complete", message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "OK", style: .default))
        present(alert, animated: true)
    }

    private func copy(_ text: String, label: String) {
        UIPasteboard.general.string = text
        UINotificationFeedbackGenerator().notificationOccurred(.success)
        Toast.show(label, in: view.window)
    }

    // MARK: Toolbar (Select mode)

    private func addSelectionToChat() {
        let roots = WorkspacePath.roots(selectedEntries())
        guard !roots.isEmpty else { return }
        setEditing(false, animated: false)
        onAddToChat?(roots.map { WorkspaceFileRef(path: $0.path, isDirectory: $0.isDirectory) })
    }

    private func moveSelection() {
        let roots = WorkspacePath.roots(selectedEntries())
        guard !roots.isEmpty, roots.allSatisfy(canMove) else { return }
        pickDestination(for: roots)
    }

    private func deleteSelection() {
        let roots = WorkspacePath.roots(selectedEntries())
        guard !roots.isEmpty, roots.allSatisfy(canDelete) else { return }
        confirmDelete(roots)
    }
}

/// Folders of the workspace, one level per screen, for Move: "Move Here"
/// is off where nothing would move or a folder would land inside itself.
final class FolderPickerViewController: UITableViewController {
    private let client: WorkspaceFilesClient
    private let directory: String
    private let rootTitle: String
    private let includeIgnored: Bool
    private let moving: [WorkspaceEntry]
    private let onPick: (String) -> Void
    private var folders: [WorkspaceEntry] = []
    private var status: String? = "Loading…"

    init(client: WorkspaceFilesClient, directory: String, rootTitle: String, includeIgnored: Bool, moving: [WorkspaceEntry], onPick: @escaping (String) -> Void) {
        self.client = client
        self.directory = directory
        self.rootTitle = rootTitle
        self.includeIgnored = includeIgnored
        self.moving = moving
        self.onPick = onPick
        super.init(style: .insetGrouped)
        title = directory.isEmpty ? rootTitle : WorkspacePath.name(of: directory)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        tableView.backgroundColor = Palette.background
        tableView.register(UITableViewCell.self, forCellReuseIdentifier: "folder")
        navigationItem.prompt = moving.count == 1 ? "Move \u{201C}\(moving[0].name)\u{201D}" : "Move \(moving.count) items"
        if directory.isEmpty {
            navigationItem.leftBarButtonItem = UIBarButtonItem(systemItem: .cancel, primaryAction: UIAction { [weak self] _ in self?.dismiss(animated: true) })
        }
        let here = UIBarButtonItem(title: "Move Here", primaryAction: UIAction { [weak self] _ in
            guard let self else { return }
            let target = self.directory
            let pick = self.onPick
            self.dismiss(animated: true) { pick(target) }
        })
        here.style = .prominent
        here.isEnabled = allowed
        here.accessibilityIdentifier = "move-here"
        toolbarItems = [.flexibleSpace(), here, .flexibleSpace()]
        Task { @MainActor in
            do {
                let page = try await client.listDirectory(directory, includeIgnored: includeIgnored)
                folders = page.entries.filter(\.isDirectory)
                status = folders.isEmpty ? "No folders inside" : nil
            } catch {
                status = error.localizedDescription
            }
            tableView.reloadData()
        }
    }

    /// Somewhere at least one entry would actually move, and no folder
    /// would move into itself.
    private var allowed: Bool {
        moving.contains { WorkspacePath.parent(of: $0.path) != directory }
            && !moving.contains { $0.isDirectory && WorkspacePath.contains($0.path, directory) && !directory.isEmpty }
    }

    private func blocked(_ folder: WorkspaceEntry) -> Bool {
        moving.contains { $0.isDirectory && WorkspacePath.contains($0.path, folder.path) }
    }

    override func numberOfSections(in tableView: UITableView) -> Int { 1 }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        status == nil ? folders.count : 1
    }

    override func tableView(_ tableView: UITableView, titleForFooterInSection section: Int) -> String? {
        directory.isEmpty ? rootTitle : directory
    }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let cell = tableView.dequeueReusableCell(withIdentifier: "folder", for: indexPath)
        var c = UIListContentConfiguration.cell()
        if let status {
            c.text = status
            c.textProperties.color = Palette.tertiary
            cell.accessoryType = .none
            cell.selectionStyle = .none
        } else {
            let folder = folders[indexPath.row]
            let off = blocked(folder)
            c.text = folder.name
            c.image = UIImage(named: workspaceIconAsset(path: folder.path, isDirectory: true))
            c.imageProperties.maximumSize = CGSize(width: 20, height: 20)
            c.textProperties.color = off ? Palette.tertiary : Palette.text
            cell.accessoryType = off ? .none : .disclosureIndicator
            cell.selectionStyle = off ? .none : .default
        }
        c.textProperties.font = Fonts.ui(.sans, 16)
        cell.contentConfiguration = c
        cell.backgroundColor = Palette.elevated
        return cell
    }

    override func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        tableView.deselectRow(at: indexPath, animated: true)
        guard status == nil, !blocked(folders[indexPath.row]) else { return }
        let next = FolderPickerViewController(client: client, directory: folders[indexPath.row].path, rootTitle: rootTitle, includeIgnored: includeIgnored, moving: moving, onPick: onPick)
        navigationController?.pushViewController(next, animated: true)
    }
}
