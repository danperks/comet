// The desktop's History surface on the phone: the checkout's commits newest
// first, paged from the host, with their branch, remote and tag labels, the
// HEAD commit marked, and how far the branch is ahead of or behind its
// integration branch. Search covers subjects and SHAs over the whole history;
// Fetch all updates remote-tracking refs. A commit opens its own diff.

import UIKit

@MainActor
final class GitHistoryViewController: UIViewController, UITableViewDataSource, UITableViewDelegate, UISearchResultsUpdating, GitChromeProviding {
    private let client: GitClient
    private var commits: [GitCommit] = []
    private var headSha: String?
    private var nextCursor: Int?
    private var totalCount: Int?
    private var comparison: GitHistoryComparison?
    private var loaded = false
    private var loading = false
    private var error: String?
    private var fetching = false
    private var query = ""
    private var pageTask: Task<Void, Never>?
    private var searchDebounce: Task<Void, Never>?

    private let table = UITableView(frame: .zero, style: .plain)
    private let empty = UIContentUnavailableView(configuration: .loading())
    private let summary = UILabel()
    private lazy var search = UISearchController(searchResultsController: nil)

    var contentScrollView: UIScrollView? { table }

    init(client: GitClient) {
        self.client = client
        super.init(nibName: nil, bundle: nil)
        title = "History"
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background

        table.translatesAutoresizingMaskIntoConstraints = false
        table.backgroundColor = .clear
        table.dataSource = self
        table.delegate = self
        table.estimatedRowHeight = 64
        table.rowHeight = UITableView.automaticDimension
        table.separatorColor = Palette.hairline
        table.separatorInset = UIEdgeInsets(top: 0, left: 36, bottom: 0, right: 0)
        table.register(GitCommitCell.self, forCellReuseIdentifier: GitCommitCell.id)
        table.accessibilityIdentifier = "git-history"
        table.keyboardDismissMode = .onDrag
        table.backgroundView = empty
        let refresh = UIRefreshControl()
        refresh.addAction(UIAction { [weak self] _ in self?.loadFirstPage() }, for: .valueChanged)
        table.refreshControl = refresh
        view.addSubview(table)

        search.searchResultsUpdater = self
        search.obscuresBackgroundDuringPresentation = false
        search.searchBar.placeholder = "Search commits"
        search.searchBar.autocapitalizationType = .none
        search.searchBar.autocorrectionType = .no
        search.searchBar.searchTextField.accessibilityIdentifier = "git-history-search"

        summary.font = Fonts.ui(.sans, 12)
        summary.textColor = Palette.secondary
        summary.numberOfLines = 0
        summary.accessibilityIdentifier = "git-history-summary"

        NSLayoutConstraint.activate([
            table.topAnchor.constraint(equalTo: view.topAnchor),
            table.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            table.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            table.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
        updateEmpty()
        refreshChrome()
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        if !loaded, !loading { loadFirstPage() }
    }

    // MARK: Loading

    private func loadFirstPage() {
        pageTask?.cancel()
        loading = false
        load(cursor: 0)
    }

    private func loadMore() {
        guard let cursor = nextCursor, !loading else { return }
        load(cursor: cursor)
    }

    private func load(cursor: Int) {
        loading = true
        let query = query
        pageTask = Task { [weak self, client] in
            let result: Result<GitHistoryPage, Error>
            do {
                result = .success(query.isEmpty
                    ? try await client.history(cursor: cursor)
                    : try await client.searchHistory(query, cursor: cursor))
            } catch {
                result = .failure(error)
            }
            guard let self, !Task.isCancelled, self.query == query else { return }
            self.loading = false
            self.table.refreshControl?.endRefreshing()
            switch result {
            case .success(let page):
                self.error = nil
                self.loaded = true
                if cursor == 0 {
                    self.commits = page.commits
                    // Search pages carry no HEAD or comparison; keep the full history's.
                    if query.isEmpty {
                        self.headSha = page.headSha
                        self.totalCount = page.totalCount
                        self.comparison = page.comparison
                    }
                } else {
                    let known = Set(self.commits.map(\.sha))
                    self.commits += page.commits.filter { !known.contains($0.sha) }
                }
                self.nextCursor = page.nextCursor
                self.table.reloadData()
            case .failure(let error):
                if cursor == 0 || self.commits.isEmpty {
                    self.error = error.localizedDescription
                } else {
                    Toast.show(error.localizedDescription, in: self.view.window)
                }
            }
            self.updateSummary()
            self.updateEmpty()
        }
    }

    func updateSearchResults(for searchController: UISearchController) {
        let text = searchController.searchBar.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard text != query else { return }
        searchDebounce?.cancel()
        searchDebounce = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(250))
            guard let self, !Task.isCancelled else { return }
            self.query = text
            self.commits = []
            self.nextCursor = nil
            self.loaded = false
            self.table.reloadData()
            self.updateEmpty()
            self.loadFirstPage()
        }
    }

    private func fetchAll() {
        guard !fetching else { return }
        fetching = true
        refreshChrome()
        Task { [weak self, client] in
            do {
                try await client.fetchAll()
                guard let self else { return }
                Toast.show("Fetched", in: self.view.window)
                self.loadFirstPage()
            } catch {
                guard let self else { return }
                Toast.show("Fetch failed: \(error.localizedDescription)", in: self.view.window)
            }
            self?.fetching = false
            self?.refreshChrome()
        }
    }

    // MARK: Chrome

    func applyChrome(to item: UINavigationItem) {
        item.searchController = search
        item.hidesSearchBarWhenScrolling = false
        item.preferredSearchBarPlacement = .stacked
        if fetching {
            let spinner = UIActivityIndicatorView(style: .medium)
            spinner.startAnimating()
            item.rightBarButtonItems = [UIBarButtonItem(customView: spinner)]
        } else {
            let fetch = UIBarButtonItem(image: UIImage(systemName: "arrow.down.circle"), primaryAction: UIAction { [weak self] _ in self?.fetchAll() })
            fetch.accessibilityLabel = "Fetch all"
            fetch.accessibilityIdentifier = "git-fetch"
            item.rightBarButtonItems = [fetch]
        }
    }

    override func willMove(toParent parent: UIViewController?) {
        super.willMove(toParent: parent)
        // Leaving the tabbed sheet: its search bar belongs to this tab only.
        if parent == nil, let container = self.parent { container.navigationItem.searchController = nil }
    }

    private func updateSummary() {
        var parts: [String] = []
        if query.isEmpty {
            if let comparison {
                switch (comparison.ahead, comparison.behind) {
                case (0, 0): parts.append("Up to date with \(comparison.base)")
                case (let a, 0): parts.append("\(a) ahead of \(comparison.base)")
                case (0, let b): parts.append("\(b) behind \(comparison.base)")
                case (let a, let b): parts.append("\(a) ahead, \(b) behind \(comparison.base)")
                }
            }
            if let totalCount { parts.append("\(totalCount) \(totalCount == 1 ? "commit" : "commits")") }
        }
        summary.text = parts.joined(separator: " · ")
        if parts.isEmpty || commits.isEmpty {
            table.tableHeaderView = nil
            return
        }
        let width = table.bounds.width > 0 ? table.bounds.width : view.bounds.width
        let size = summary.sizeThatFits(CGSize(width: width - 32, height: .greatestFiniteMagnitude))
        let header = UIView(frame: CGRect(x: 0, y: 0, width: width, height: ceil(size.height) + 16))
        summary.frame = CGRect(x: 16, y: 8, width: width - 32, height: ceil(size.height))
        summary.autoresizingMask = [.flexibleWidth]
        header.addSubview(summary)
        table.tableHeaderView = header
    }

    private func updateEmpty() {
        guard isViewLoaded else { return }
        if !commits.isEmpty {
            empty.isHidden = true
            return
        }
        empty.isHidden = false
        var c: UIContentUnavailableConfiguration
        if let error {
            c = .empty()
            c.image = UIImage(systemName: "exclamationmark.triangle")
            c.text = "Couldn\u{2019}t load history"
            c.secondaryText = error
            var retry = UIButton.Configuration.bordered()
            retry.title = "Try Again"
            c.button = retry
            c.buttonProperties.primaryAction = UIAction { [weak self] _ in
                self?.error = nil
                self?.updateEmpty()
                self?.loadFirstPage()
            }
        } else if loaded {
            c = .empty()
            c.image = UIImage(systemName: query.isEmpty ? "clock" : "magnifyingglass")
            c.text = query.isEmpty ? "No commits yet" : "No matching commits"
        } else {
            c = .loading()
            c.text = query.isEmpty ? "Loading history\u{2026}" : "Searching\u{2026}"
        }
        empty.configuration = c
    }

    // MARK: Table

    func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int { commits.count }

    func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let cell = tableView.dequeueReusableCell(withIdentifier: GitCommitCell.id, for: indexPath) as! GitCommitCell
        let commit = commits[indexPath.row]
        cell.configure(commit, isHead: commit.sha == headSha)
        return cell
    }

    func tableView(_ tableView: UITableView, willDisplay cell: UITableViewCell, forRowAt indexPath: IndexPath) {
        if indexPath.row >= commits.count - 20 { loadMore() }
    }

    func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        tableView.deselectRow(at: indexPath, animated: true)
        let commit = commits[indexPath.row]
        let diff = GitDiffViewController(client: client, scope: .commit(commit), currentBranch: nil)
        (parent?.navigationController ?? navigationController)?.pushViewController(diff, animated: true)
    }

    func tableView(_ tableView: UITableView, contextMenuConfigurationForRowAt indexPath: IndexPath, point: CGPoint) -> UIContextMenuConfiguration? {
        let commit = commits[indexPath.row]
        return UIContextMenuConfiguration(actionProvider: { _ in
            UIMenu(children: [
                UIAction(title: "Copy SHA", image: UIImage(systemName: "number")) { _ in UIPasteboard.general.string = commit.sha },
                UIAction(title: "Copy Message", image: UIImage(systemName: "text.quote")) { _ in UIPasteboard.general.string = commit.subject },
            ])
        })
    }
}

// MARK: Cell

final class GitCommitCell: UITableViewCell {
    static let id = "git-commit"
    private let dot = UIView()
    private let subject = UILabel()
    private let refs = UILabel()
    private let meta = UILabel()
    private var isHead = false

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        backgroundColor = .clear
        accessoryType = .disclosureIndicator
        dot.layer.cornerRadius = 4
        dot.layer.borderWidth = 1.5
        subject.font = Fonts.ui(.sansMedium, 15)
        subject.textColor = Palette.text
        subject.numberOfLines = 2
        refs.numberOfLines = 0
        meta.font = Fonts.ui(.sans, 12)
        meta.textColor = Palette.secondary
        meta.numberOfLines = 1
        let stack = UIStackView(arrangedSubviews: [subject, refs, meta])
        stack.axis = .vertical
        stack.spacing = 3
        for v in [dot, stack] {
            v.translatesAutoresizingMaskIntoConstraints = false
            contentView.addSubview(v)
        }
        NSLayoutConstraint.activate([
            dot.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 16),
            dot.widthAnchor.constraint(equalToConstant: 8),
            dot.heightAnchor.constraint(equalToConstant: 8),
            dot.centerYAnchor.constraint(equalTo: subject.firstBaselineAnchor, constant: -4),
            stack.leadingAnchor.constraint(equalTo: dot.trailingAnchor, constant: 12),
            stack.trailingAnchor.constraint(equalTo: contentView.layoutMarginsGuide.trailingAnchor),
            stack.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 10),
            stack.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -10),
        ])
        // CGColor borders don't follow the appearance on their own.
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (cell: GitCommitCell, _: UITraitCollection) in cell.paintDot() }
    }

    required init?(coder: NSCoder) { fatalError() }

    func configure(_ commit: GitCommit, isHead: Bool) {
        subject.text = commit.subject.isEmpty ? "(no message)" : commit.subject
        self.isHead = isHead
        paintDot()
        refs.attributedText = Self.refLabels(commit.refs)
        refs.isHidden = commit.refs.isEmpty
        let meta = NSMutableAttributedString(string: [commit.authorName, GitTime.ago(commit.authoredAt)]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · "))
        if meta.length > 0 { meta.append(NSAttributedString(string: " · ")) }
        meta.append(NSAttributedString(string: commit.shortSha, attributes: [.font: Fonts.ui(.mono, 11), .foregroundColor: Palette.tertiary]))
        self.meta.attributedText = meta
        accessibilityLabel = [commit.subject, isHead ? "HEAD" : nil, commit.refs.map(\.label).joined(separator: ", "),
                              commit.authorName, GitTime.ago(commit.authoredAt), commit.shortSha]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: ", ")
        accessibilityIdentifier = "git-commit-\(commit.shortSha)"
    }

    private func paintDot() {
        dot.layer.borderColor = (isHead ? Palette.accent : Palette.tertiary).resolvedColor(with: traitCollection).cgColor
        dot.backgroundColor = isHead ? Palette.accent : .clear
    }

    /// Branch, remote and tag names as tinted words with their glyphs.
    static func refLabels(_ refs: [GitRef]) -> NSAttributedString {
        let out = NSMutableAttributedString()
        for (i, ref) in refs.enumerated() {
            if i > 0 { out.append(NSAttributedString(string: "   ")) }
            let (symbol, color): (String, UIColor) = switch ref.kind {
            case .branch: ("arrow.trianglehead.branch", Palette.accent)
            case .remote: ("cloud", Palette.projectDots[4])
            case .tag: ("tag", Palette.warning)
            }
            let attachment = NSTextAttachment()
            attachment.image = UIImage(systemName: symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 10, weight: .semibold))?
                .withTintColor(color, renderingMode: .alwaysOriginal)
            out.append(NSAttributedString(attachment: attachment))
            out.append(NSAttributedString(string: "\u{2009}\(ref.label)", attributes: [.font: Fonts.ui(.monoMedium, 11), .foregroundColor: color]))
        }
        return out
    }
}
