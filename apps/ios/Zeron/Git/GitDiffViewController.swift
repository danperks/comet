// The desktop's Diffs surface on the phone: the chat's checkout as unified
// diffs, file by file, under the desktop's scope menu (Working tree, Branch
// changes against a chosen base, Latest turn). Opened from History it shows
// one commit's own changes. The working tree offers Discard changes behind a
// confirmation; the host refuses it while an agent works in the checkout.
// While the screen shows, the capture refreshes every few seconds and
// repaints only when its checksum moves.

import UIKit

@MainActor
final class GitDiffViewController: UIViewController, UITableViewDataSource, UITableViewDelegate, GitChromeProviding {
    private let client: GitClient
    private var scope: GitDiffScope
    private let currentBranch: String?
    private var branches: [String] = []
    private var branchesLoaded = false

    private var diff: GitCheckoutDiff?
    private var sections: [Section] = []
    private var collapsed = Set<String>()
    private var error: String?
    private var loading = false
    private var loadTask: Task<Void, Never>?
    private var pollTask: Task<Void, Never>?
    private var discarding = false

    private struct Section {
        var summary: GitDiffFileSummary
        var patch: GitFilePatch?
    }

    private let table = UITableView(frame: .zero, style: .plain)
    private let scopeButton = UIButton(type: .system)
    private let totals = UILabel()
    private let bar = UIView()
    private let banner = UILabel()
    private let empty = UIContentUnavailableView(configuration: .loading())

    /// Files with more diff lines than this start folded.
    private static let foldOver = 400
    private static let pollInterval: Duration = .seconds(5)

    var contentScrollView: UIScrollView? { table }

    init(client: GitClient, scope: GitDiffScope, currentBranch: String?) {
        self.client = client
        self.scope = scope
        self.currentBranch = currentBranch
        super.init(nibName: nil, bundle: nil)
        if case .commit(let commit) = scope {
            title = commit.subject
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.largeTitleDisplayMode = .never
        if case .commit(let commit) = scope {
            navigationItem.subtitle = [commit.shortSha, commit.authorName, GitTime.ago(commit.authoredAt)]
                .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        }

        bar.translatesAutoresizingMaskIntoConstraints = false
        bar.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 0, leading: 16, bottom: 0, trailing: 16)
        view.addSubview(bar)

        var config = UIButton.Configuration.plain()
        config.contentInsets = NSDirectionalEdgeInsets(top: 6, leading: 0, bottom: 6, trailing: 8)
        config.imagePlacement = .trailing
        config.imagePadding = 4
        config.image = UIImage(systemName: "chevron.up.chevron.down", withConfiguration: UIImage.SymbolConfiguration(pointSize: 10, weight: .semibold))
        config.baseForegroundColor = Palette.text
        scopeButton.configuration = config
        scopeButton.showsMenuAsPrimaryAction = true
        scopeButton.accessibilityIdentifier = "git-diff-scope"
        scopeButton.translatesAutoresizingMaskIntoConstraints = false
        bar.addSubview(scopeButton)

        totals.font = Fonts.ui(.mono, 12)
        totals.textAlignment = .right
        totals.translatesAutoresizingMaskIntoConstraints = false
        totals.accessibilityIdentifier = "git-diff-totals"
        totals.setContentCompressionResistancePriority(.required, for: .horizontal)
        bar.addSubview(totals)

        let rule = UIView()
        rule.backgroundColor = Palette.hairline
        rule.translatesAutoresizingMaskIntoConstraints = false
        bar.addSubview(rule)

        table.translatesAutoresizingMaskIntoConstraints = false
        table.backgroundColor = .clear
        table.separatorStyle = .none
        table.dataSource = self
        table.delegate = self
        table.estimatedRowHeight = 20
        table.rowHeight = UITableView.automaticDimension
        table.estimatedSectionHeaderHeight = 44
        table.sectionHeaderHeight = UITableView.automaticDimension
        table.sectionHeaderTopPadding = 0
        table.register(GitDiffLineCell.self, forCellReuseIdentifier: GitDiffLineCell.id)
        table.register(GitDiffNoteCell.self, forCellReuseIdentifier: GitDiffNoteCell.id)
        table.register(GitDiffFileHeader.self, forHeaderFooterViewReuseIdentifier: GitDiffFileHeader.id)
        table.accessibilityIdentifier = "git-diff"
        let refresh = UIRefreshControl()
        refresh.addAction(UIAction { [weak self] _ in self?.reload(userInitiated: true) }, for: .valueChanged)
        table.refreshControl = refresh
        table.backgroundView = empty
        view.addSubview(table)

        banner.font = Fonts.ui(.sans, 12)
        banner.textColor = Palette.warning
        banner.numberOfLines = 0
        banner.textAlignment = .center

        let hideBar = { if case .commit = self.scope { return true } else { return false } }()
        bar.isHidden = hideBar
        NSLayoutConstraint.activate([
            bar.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor),
            bar.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            bar.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            bar.heightAnchor.constraint(equalToConstant: hideBar ? 0 : 40),
            scopeButton.leadingAnchor.constraint(equalTo: bar.layoutMarginsGuide.leadingAnchor),
            scopeButton.centerYAnchor.constraint(equalTo: bar.centerYAnchor),
            scopeButton.trailingAnchor.constraint(lessThanOrEqualTo: totals.leadingAnchor, constant: -8),
            totals.trailingAnchor.constraint(equalTo: bar.layoutMarginsGuide.trailingAnchor),
            totals.centerYAnchor.constraint(equalTo: bar.centerYAnchor),
            rule.leadingAnchor.constraint(equalTo: bar.leadingAnchor),
            rule.trailingAnchor.constraint(equalTo: bar.trailingAnchor),
            rule.bottomAnchor.constraint(equalTo: bar.bottomAnchor),
            rule.heightAnchor.constraint(equalToConstant: 1 / (traitCollection.displayScale > 0 ? traitCollection.displayScale : 3)),
            table.topAnchor.constraint(equalTo: bar.bottomAnchor),
            table.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            table.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            table.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
        updateBar()
        updateEmpty()
        refreshChrome()
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        if diff == nil, !loading { reload(userInitiated: false) }
        startPolling()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        pollTask?.cancel()
        pollTask = nil
    }

    // MARK: Loading

    private func reload(userInitiated: Bool) {
        if case .branch(nil) = scope {
            loadBranchesThenReload()
            return
        }
        loadTask?.cancel()
        loading = true
        if diff == nil { updateEmpty() }
        let scope = scope
        loadTask = Task { [weak self, client] in
            let result: Result<GitCheckoutDiff, Error>
            do { result = .success(try await client.diff(scope)) } catch { result = .failure(error) }
            guard let self, !Task.isCancelled, self.scope == scope else { return }
            self.loading = false
            self.table.refreshControl?.endRefreshing()
            switch result {
            case .success(let diff):
                self.error = nil
                if diff.checksum != self.diff?.checksum || userInitiated || self.sections.isEmpty {
                    self.apply(diff)
                }
            case .failure(let error):
                // A failed refresh keeps the last capture on screen.
                if self.diff == nil || userInitiated {
                    self.error = error.localizedDescription
                    if userInitiated, self.diff != nil { Toast.show(error.localizedDescription, in: self.view.window) }
                }
            }
            self.updateEmpty()
        }
    }

    private func loadBranchesThenReload() {
        Task { [weak self, client] in
            let branches = (try? await client.branches()) ?? []
            guard let self else { return }
            self.branches = branches
            self.branchesLoaded = true
            if case .branch(nil) = self.scope {
                guard let base = GitBaseRef.preferred(branches, current: self.currentBranch) else {
                    self.error = "No branch to compare with"
                    self.loading = false
                    self.updateEmpty()
                    return
                }
                self.scope = .branch(base: base)
                self.updateBar()
            }
            self.reload(userInitiated: false)
        }
    }

    private func startPolling() {
        if case .commit = scope { return }
        guard pollTask == nil else { return }
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: Self.pollInterval)
                guard let self, !Task.isCancelled else { return }
                if !self.loading, !self.discarding, self.view.window != nil, !self.table.isDragging {
                    self.reload(userInitiated: false)
                }
            }
        }
    }

    private func setScope(_ scope: GitDiffScope) {
        guard scope != self.scope else { return }
        self.scope = scope
        diff = nil
        sections = []
        error = nil
        table.reloadData()
        updateBar()
        updateEmpty()
        refreshChrome()
        reload(userInitiated: false)
    }

    private func apply(_ diff: GitCheckoutDiff) {
        let firstLoad = self.diff == nil
        self.diff = diff
        var patches = Dictionary(UnifiedDiff.parse(diff.patch).map { ($0.path, $0) }, uniquingKeysWith: { a, _ in a })
        var sections = diff.files.map { file -> Section in
            Section(summary: file, patch: patches.removeValue(forKey: file.path))
        }
        // Hunks the summary didn't list (shouldn't happen) still show.
        for patch in patches.values.sorted(by: { $0.path < $1.path }) {
            let adds = patch.lines.filter { $0.kind == .added }.count
            let dels = patch.lines.filter { $0.kind == .removed }.count
            sections.append(Section(summary: GitDiffFileSummary(path: patch.path, oldPath: patch.oldPath, status: "modified",
                                                                additions: UInt32(adds), deletions: UInt32(dels), binary: patch.binary),
                                    patch: patch))
        }
        if firstLoad {
            collapsed = Set(sections.filter { ($0.patch?.lines.count ?? 0) > Self.foldOver }.map(\.summary.path))
        }
        self.sections = sections
        table.tableHeaderView = diff.truncated ? truncatedHeader() : nil
        table.reloadData()
        updateBar()
        refreshChrome()
    }

    private func truncatedHeader() -> UIView {
        banner.text = "Large diff — some files show only their totals."
        let size = banner.sizeThatFits(CGSize(width: table.bounds.width - 32, height: .greatestFiniteMagnitude))
        let header = UIView(frame: CGRect(x: 0, y: 0, width: table.bounds.width, height: size.height + 16))
        banner.frame = header.bounds.insetBy(dx: 16, dy: 8)
        banner.autoresizingMask = [.flexibleWidth]
        header.addSubview(banner)
        return header
    }

    // MARK: Bar and chrome

    private func updateBar() {
        guard isViewLoaded else { return }
        var title: String
        switch scope {
        case .branch(let base?): title = "\(scope.label) vs \(base)"
        default: title = scope.label
        }
        var config = scopeButton.configuration
        config?.attributedTitle = AttributedString(title, attributes: AttributeContainer([.font: Fonts.ui(.sansMedium, 14)]))
        scopeButton.configuration = config
        scopeButton.menu = scopeMenu()

        let text = NSMutableAttributedString()
        if let diff, !diff.isClean {
            let count = diff.files.count
            text.append(NSAttributedString(string: "\(count) \(count == 1 ? "file" : "files")  ", attributes: [.font: Fonts.ui(.sans, 12), .foregroundColor: Palette.secondary]))
            text.append(NSAttributedString(string: "+\(diff.additions)", attributes: [.foregroundColor: Palette.success]))
            text.append(NSAttributedString(string: " \u{2212}\(diff.deletions)", attributes: [.foregroundColor: Palette.danger]))
        }
        totals.attributedText = text
    }

    private func scopeMenu() -> UIMenu {
        let current = scope
        func item(_ scope: GitDiffScope, _ symbol: String) -> UIAction {
            let on: Bool
            switch (scope, current) {
            case (.workingTree, .workingTree), (.latestTurn, .latestTurn), (.branch, .branch): on = true
            default: on = false
            }
            return UIAction(title: scope.label, image: UIImage(systemName: symbol), state: on ? .on : .off) { [weak self] _ in
                guard let self else { return }
                if case .branch = scope, case .branch = self.scope { return }
                self.setScope(scope)
            }
        }
        var children: [UIMenuElement] = [
            item(.workingTree, "pencil.and.list.clipboard"),
            item(.branch(base: nil), "arrow.trianglehead.branch"),
            item(.latestTurn, "arrow.uturn.backward"),
        ]
        if case .branch(let base) = current {
            let bases = UIDeferredMenuElement.uncached { [weak self] done in
                guard let self else { return done([]) }
                let build = { [weak self] () -> [UIMenuElement] in
                    guard let self else { return [] }
                    let names = self.branches.filter { $0 != self.currentBranch }
                    if names.isEmpty { return [UIAction(title: "No other branches", attributes: .disabled) { _ in }] }
                    return names.map { name in
                        UIAction(title: name, state: name == base ? .on : .off) { [weak self] _ in self?.setScope(.branch(base: name)) }
                    }
                }
                if self.branchesLoaded { return done(build()) }
                Task { [weak self] in
                    guard let self else { return done([]) }
                    self.branches = (try? await self.client.branches()) ?? []
                    self.branchesLoaded = true
                    done(build())
                }
            }
            children.append(UIMenu(title: "Compare With", subtitle: base, image: UIImage(systemName: "arrow.left.arrow.right"), children: [bases]))
        }
        return UIMenu(children: children)
    }

    func applyChrome(to item: UINavigationItem) {
        guard case .workingTree = scope, let diff, !diff.isClean, !diff.truncated else {
            item.rightBarButtonItems = []
            return
        }
        let discard = UIBarButtonItem(image: UIImage(systemName: "arrow.uturn.backward.circle"), primaryAction: UIAction { [weak self] _ in
            self?.confirmDiscard()
        })
        discard.accessibilityLabel = "Discard changes"
        discard.accessibilityIdentifier = "git-discard"
        discard.isEnabled = !discarding
        item.rightBarButtonItems = [discard]
    }

    private func confirmDiscard() {
        guard case .workingTree = scope, let diff, !diff.isClean else { return }
        let count = diff.files.count
        let alert = UIAlertController(
            title: "Discard working tree changes?",
            message: "This permanently restores \(count) \(count == 1 ? "file" : "files") to HEAD and deletes untracked files. This can\u{2019}t be undone.",
            preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Discard Changes", style: .destructive) { [weak self] _ in
            self?.discard(diff)
        })
        present(alert, animated: true)
    }

    private func discard(_ diff: GitCheckoutDiff) {
        discarding = true
        refreshChrome()
        Task { [weak self, client] in
            do {
                try await client.discardWorkingTree(checkoutId: diff.checkoutId, checksum: diff.checksum)
                UINotificationFeedbackGenerator().notificationOccurred(.success)
            } catch {
                guard let self else { return }
                Toast.show("Couldn\u{2019}t discard: \(error.localizedDescription)", in: self.view.window)
            }
            guard let self else { return }
            self.discarding = false
            self.reload(userInitiated: true)
        }
    }

    // MARK: Empty / unavailable

    /// In the table's background, so the scope bar stays usable.
    private func updateEmpty() {
        guard isViewLoaded else { return }
        if let diff, !sections.isEmpty || !diff.isClean {
            empty.isHidden = true
            return
        }
        empty.isHidden = false
        if let diff, diff.isClean {
            var c = UIContentUnavailableConfiguration.empty()
            c.image = UIImage(systemName: "checkmark.circle")
            switch scope {
            case .workingTree:
                c.text = "No uncommitted changes"
                c.secondaryText = currentBranch.map { "\($0) is clean." }
            case .branch(let base):
                c.text = "No branch changes"
                c.secondaryText = base.map { "Nothing differs from \($0)." }
            case .latestTurn:
                c.text = "No changes this turn"
            case .commit:
                c.text = "No file changes"
            }
            empty.configuration = c
            return
        }
        if let error {
            let noTurn = error == "no turn recorded"
            var c = UIContentUnavailableConfiguration.empty()
            c.image = UIImage(systemName: noTurn ? "clock" : "exclamationmark.triangle")
            c.text = noTurn ? "No turn yet" : "Couldn\u{2019}t load diffs"
            c.secondaryText = noTurn ? "Latest turn shows changes once the agent runs here." : error
            var retry = UIButton.Configuration.bordered()
            retry.title = "Try Again"
            c.button = retry
            c.buttonProperties.primaryAction = UIAction { [weak self] _ in
                self?.error = nil
                self?.reload(userInitiated: true)
                self?.updateEmpty()
            }
            empty.configuration = c
            return
        }
        var c = UIContentUnavailableConfiguration.loading()
        c.text = "Loading diffs\u{2026}"
        empty.configuration = c
    }

    // MARK: Table

    func numberOfSections(in tableView: UITableView) -> Int { sections.count }

    private func rows(_ section: Section) -> Int {
        if collapsed.contains(section.summary.path) { return 0 }
        guard let patch = section.patch, !patch.binary, !patch.lines.isEmpty else { return 1 }
        return patch.lines.count
    }

    func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        rows(sections[section])
    }

    func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let section = sections[indexPath.section]
        guard let patch = section.patch, !patch.binary, !patch.lines.isEmpty else {
            let cell = tableView.dequeueReusableCell(withIdentifier: GitDiffNoteCell.id, for: indexPath) as! GitDiffNoteCell
            let binary = section.summary.binary || section.patch?.binary == true
            cell.label.text = binary ? "Binary file" : (diff?.truncated == true ? "Not shown \u{2014} the diff is too large" : "No content changes")
            return cell
        }
        let cell = tableView.dequeueReusableCell(withIdentifier: GitDiffLineCell.id, for: indexPath) as! GitDiffLineCell
        cell.configure(patch.lines[indexPath.row])
        return cell
    }

    func tableView(_ tableView: UITableView, viewForHeaderInSection index: Int) -> UIView? {
        let header = tableView.dequeueReusableHeaderFooterView(withIdentifier: GitDiffFileHeader.id) as! GitDiffFileHeader
        let section = sections[index]
        header.configure(section.summary, collapsed: collapsed.contains(section.summary.path))
        header.onTap = { [weak self, weak header] in
            guard let self else { return }
            let path = section.summary.path
            if self.collapsed.remove(path) == nil { self.collapsed.insert(path) }
            header?.setCollapsed(self.collapsed.contains(path))
            guard let now = self.sections.firstIndex(where: { $0.summary.path == path }) else { return }
            UIView.performWithoutAnimation {
                self.table.reloadSections(IndexSet(integer: now), with: .none)
            }
        }
        header.onCopyPath = { UIPasteboard.general.string = section.summary.path }
        return header
    }

    func tableView(_ tableView: UITableView, shouldHighlightRowAt indexPath: IndexPath) -> Bool { false }

    func tableView(_ tableView: UITableView, contextMenuConfigurationForRowAt indexPath: IndexPath, point: CGPoint) -> UIContextMenuConfiguration? {
        guard let patch = sections[indexPath.section].patch, indexPath.row < patch.lines.count else { return nil }
        let line = patch.lines[indexPath.row]
        return UIContextMenuConfiguration(actionProvider: { _ in
            UIMenu(children: [UIAction(title: "Copy Line", image: UIImage(systemName: "doc.on.doc")) { _ in
                UIPasteboard.general.string = line.text
            }])
        })
    }
}

// MARK: Cells

final class GitDiffFileHeader: UITableViewHeaderFooterView {
    static let id = "git-file"
    var onTap: (() -> Void)?
    var onCopyPath: (() -> Void)?
    private let chevron = UIImageView()
    private let badge = UILabel()
    private let name = UILabel()
    private let stats = UILabel()

    override init(reuseIdentifier: String?) {
        super.init(reuseIdentifier: reuseIdentifier)
        var bg = UIBackgroundConfiguration.clear()
        bg.backgroundColor = Palette.background
        backgroundConfiguration = bg

        chevron.tintColor = Palette.tertiary
        chevron.preferredSymbolConfiguration = UIImage.SymbolConfiguration(pointSize: 11, weight: .semibold)
        chevron.contentMode = .center
        badge.font = Fonts.ui(.monoSemibold, 11)
        badge.textAlignment = .center
        name.numberOfLines = 2
        name.lineBreakMode = .byTruncatingHead
        stats.font = Fonts.ui(.mono, 12)
        stats.setContentCompressionResistancePriority(.required, for: .horizontal)
        stats.setContentHuggingPriority(.required, for: .horizontal)

        let rule = UIView()
        rule.backgroundColor = Palette.hairline
        for v in [chevron, badge, name, stats, rule] {
            v.translatesAutoresizingMaskIntoConstraints = false
            contentView.addSubview(v)
        }
        let m = contentView.layoutMarginsGuide
        NSLayoutConstraint.activate([
            chevron.leadingAnchor.constraint(equalTo: m.leadingAnchor),
            chevron.widthAnchor.constraint(equalToConstant: 14),
            chevron.centerYAnchor.constraint(equalTo: contentView.centerYAnchor),
            badge.leadingAnchor.constraint(equalTo: chevron.trailingAnchor, constant: 6),
            badge.widthAnchor.constraint(equalToConstant: 14),
            badge.centerYAnchor.constraint(equalTo: contentView.centerYAnchor),
            name.leadingAnchor.constraint(equalTo: badge.trailingAnchor, constant: 8),
            name.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 10),
            name.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -10),
            name.trailingAnchor.constraint(lessThanOrEqualTo: stats.leadingAnchor, constant: -8),
            stats.trailingAnchor.constraint(equalTo: m.trailingAnchor),
            stats.centerYAnchor.constraint(equalTo: contentView.centerYAnchor),
            rule.leadingAnchor.constraint(equalTo: contentView.leadingAnchor),
            rule.trailingAnchor.constraint(equalTo: contentView.trailingAnchor),
            rule.topAnchor.constraint(equalTo: contentView.topAnchor),
            rule.heightAnchor.constraint(equalToConstant: 1 / (traitCollection.displayScale > 0 ? traitCollection.displayScale : 3)),
        ])
        contentView.addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(tapped)))
        contentView.addInteraction(UIContextMenuInteraction(delegate: self))
        isAccessibilityElement = true
        accessibilityTraits = .button
    }

    required init?(coder: NSCoder) { fatalError() }

    @objc private func tapped() { onTap?() }

    func setCollapsed(_ collapsed: Bool) {
        chevron.image = UIImage(systemName: collapsed ? "chevron.right" : "chevron.down")
        accessibilityValue = collapsed ? "Collapsed" : "Expanded"
    }

    func configure(_ file: GitDiffFileSummary, collapsed: Bool) {
        setCollapsed(collapsed)
        let (letter, color) = Self.badge(file.status)
        badge.text = letter
        badge.textColor = color
        let path = file.path as NSString
        let dir = path.deletingLastPathComponent
        let text = NSMutableAttributedString(string: path.lastPathComponent, attributes: [
            .font: Fonts.ui(.sansMedium, 14), .foregroundColor: Palette.text,
        ])
        if !dir.isEmpty {
            text.append(NSAttributedString(string: "  \(dir)", attributes: [.font: Fonts.ui(.sans, 12), .foregroundColor: Palette.tertiary]))
        }
        if let old = file.oldPath, old != file.path {
            text.append(NSAttributedString(string: "\nfrom \(old)", attributes: [.font: Fonts.ui(.sans, 12), .foregroundColor: Palette.tertiary]))
        }
        name.attributedText = text
        let s = NSMutableAttributedString()
        if file.additions > 0 || file.deletions == 0 {
            s.append(NSAttributedString(string: "+\(file.additions)", attributes: [.foregroundColor: Palette.success]))
        }
        if file.deletions > 0 {
            s.append(NSAttributedString(string: " \u{2212}\(file.deletions)", attributes: [.foregroundColor: Palette.danger]))
        }
        stats.attributedText = s
        accessibilityLabel = "\(file.path), \(file.status), \(file.additions) added, \(file.deletions) removed"
        accessibilityIdentifier = "git-file-\(file.path)"
    }

    static func badge(_ status: String) -> (String, UIColor) {
        switch status {
        case "added", "untracked": return ("A", Palette.success)
        case "deleted": return ("D", Palette.danger)
        case "renamed": return ("R", Palette.accent)
        case "copied": return ("C", Palette.accent)
        case "unmerged": return ("U", Palette.warning)
        default: return ("M", Palette.warning)
        }
    }
}

extension GitDiffFileHeader: UIContextMenuInteractionDelegate {
    func contextMenuInteraction(_ interaction: UIContextMenuInteraction, configurationForMenuAtLocation location: CGPoint) -> UIContextMenuConfiguration? {
        UIContextMenuConfiguration(actionProvider: { [weak self] _ in
            UIMenu(children: [UIAction(title: "Copy Path", image: UIImage(systemName: "doc.on.doc")) { _ in self?.onCopyPath?() }])
        })
    }
}

final class GitDiffLineCell: UITableViewCell {
    static let id = "git-line"
    private let gutter = UILabel()
    private let text = UILabel()
    private let marker = UIView()

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        selectionStyle = .none
        gutter.font = Fonts.ui(.mono, 10)
        gutter.textColor = Palette.tertiary
        gutter.textAlignment = .right
        text.font = Fonts.ui(.mono, 12)
        text.numberOfLines = 0
        text.lineBreakMode = .byCharWrapping
        for v in [marker, gutter, text] {
            v.translatesAutoresizingMaskIntoConstraints = false
            contentView.addSubview(v)
        }
        NSLayoutConstraint.activate([
            marker.leadingAnchor.constraint(equalTo: contentView.leadingAnchor),
            marker.topAnchor.constraint(equalTo: contentView.topAnchor),
            marker.bottomAnchor.constraint(equalTo: contentView.bottomAnchor),
            marker.widthAnchor.constraint(equalToConstant: 2),
            gutter.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 4),
            gutter.widthAnchor.constraint(equalToConstant: 30),
            gutter.firstBaselineAnchor.constraint(equalTo: text.firstBaselineAnchor),
            text.leadingAnchor.constraint(equalTo: gutter.trailingAnchor, constant: 8),
            text.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -10),
            text.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 1),
            text.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -1),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    func configure(_ line: GitDiffLine) {
        let number = line.newLine ?? line.oldLine
        gutter.text = number.map(String.init)
        text.text = line.text.isEmpty ? " " : line.text.replacingOccurrences(of: "\t", with: "    ")
        switch line.kind {
        case .added:
            contentView.backgroundColor = Palette.color(.diffAddWash)
            marker.backgroundColor = Palette.color(.diffAddBar)
            text.textColor = Palette.color(.codeText)
            text.font = Fonts.ui(.mono, 12)
        case .removed:
            contentView.backgroundColor = Palette.color(.diffDelWash)
            marker.backgroundColor = Palette.color(.diffDelBar)
            text.textColor = Palette.color(.codeText)
            text.font = Fonts.ui(.mono, 12)
        case .hunk:
            contentView.backgroundColor = Palette.color(.diffHunk)
            marker.backgroundColor = .clear
            text.textColor = Palette.secondary
            text.font = Fonts.ui(.mono, 11)
        case .context:
            contentView.backgroundColor = .clear
            marker.backgroundColor = .clear
            text.textColor = Palette.color(.codeText)
            text.font = Fonts.ui(.mono, 12)
        case .note:
            contentView.backgroundColor = .clear
            marker.backgroundColor = .clear
            text.textColor = Palette.tertiary
            text.font = Fonts.ui(.monoItalic, 11)
        }
        let sign: String
        switch line.kind {
        case .added: sign = "added"
        case .removed: sign = "removed"
        default: sign = ""
        }
        accessibilityLabel = [sign, number.map { "line \($0)" }, line.text].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: ", ")
    }
}

final class GitDiffNoteCell: UITableViewCell {
    static let id = "git-note"
    let label = UILabel()

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        selectionStyle = .none
        backgroundColor = .clear
        label.font = Fonts.ui(.sans, 13)
        label.textColor = Palette.tertiary
        label.translatesAutoresizingMaskIntoConstraints = false
        contentView.addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: contentView.layoutMarginsGuide.leadingAnchor, constant: 28),
            label.trailingAnchor.constraint(equalTo: contentView.layoutMarginsGuide.trailingAnchor),
            label.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 8),
            label.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -10),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }
}
