import UIKit

/// One row in the Slack or pull-request list a count pill opens.
struct CountListRow {
    var title: String
    var subtitle: String
    var accessibilityLabel: String
    var tint: UIColor
    var open: () -> Void
}

/// Relative age of the latest post, matching the short "4m" / "2h" / "3d" form.
enum PostedAge {
    static func label(postedAtMs: UInt64, nowMs: Int64) -> String? {
        guard postedAtMs > 0 else { return nil }
        let seconds = max(0, nowMs - Int64(postedAtMs)) / 1000
        if seconds < 60 { return "now" }
        let minutes = seconds / 60
        if minutes < 60 { return "\(minutes)m" }
        let hours = minutes / 60
        if hours < 24 { return "\(hours)h" }
        return "\(hours / 24)d"
    }

    static func newest(_ times: [UInt64]) -> UInt64 {
        times.max() ?? 0
    }
}

/// Slack threads and pull requests share the companions' count-pill shape:
/// hidden at zero, one capsule with a count at one or more, a list on tap.
enum ComposerCountPills {
    static func slackLabel(_ count: Int) -> String { "\(count) Slack threads" }
    static func pullRequestLabel(_ count: Int) -> String { "\(count) pull requests" }

    static func slackRows(_ threads: [SlackPill], nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000), open: @escaping (String) -> Void) -> [CountListRow] {
        threads.map { thread in
            let url = thread.url
            let age = PostedAge.label(postedAtMs: thread.postedAtMs, nowMs: nowMs)
            return CountListRow(
                title: thread.label,
                subtitle: age.map { "Open in Slack · \($0)" } ?? "Open in Slack",
                accessibilityLabel: age.map { "\(thread.accessibilityLabel), \($0)" } ?? thread.accessibilityLabel,
                tint: Palette.tertiary,
                open: { open(url) }
            )
        }
    }

    static func pullRequestRows(_ prs: [PullRequest], nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000), open: @escaping (String) -> Void) -> [CountListRow] {
        prs.map { pr in
            let url = pr.url
            let state = Self.word(pr.state)
            let age = PostedAge.label(postedAtMs: pr.postedAtMs, nowMs: nowMs)
            let subtitle = "#\(pr.number) · \(pr.provider) · \(state)"
            return CountListRow(
                title: pr.title.isEmpty ? "PR #\(pr.number)" : pr.title,
                subtitle: age.map { "\(subtitle) · \($0)" } ?? subtitle,
                accessibilityLabel: "Pull request \(pr.number), \(state)",
                tint: Self.tone(pr.state),
                open: { open(url) }
            )
        }
    }

    static func pillText(count: Int, postedAtMs: UInt64, nowMs: Int64) -> String {
        guard let age = PostedAge.label(postedAtMs: postedAtMs, nowMs: nowMs) else { return "\(count)" }
        return "\(count) · \(age)"
    }

    /// One PR keeps its own colour. Several roll up: open wins, then merged, then closed.
    static func rollupTone(_ prs: [PullRequest]) -> UIColor {
        if prs.contains(where: { $0.state == .open }) { return tone(.open) }
        if prs.contains(where: { $0.state == .merged }) { return tone(.merged) }
        return tone(.closed)
    }

    static func tone(_ state: PullRequestState) -> UIColor {
        switch state {
        case .open: PRBadgeView.tone(.open)
        case .merged: PRBadgeView.tone(.merged)
        case .closed: PRBadgeView.tone(.closed)
        }
    }

    private static func word(_ state: PullRequestState) -> String {
        switch state {
        case .open: "Open"
        case .merged: "Merged"
        case .closed: "Closed"
        }
    }
}

/// The list a count pill presents. Same glass list language as the companions sheet: one row per item.
final class CountListController: UITableViewController {
    private let rows: [CountListRow]
    private let onPick: (CountListRow) -> Void

    init(title: String, rows: [CountListRow], onPick: @escaping (CountListRow) -> Void) {
        self.rows = rows
        self.onPick = onPick
        super.init(style: .insetGrouped)
        self.title = title
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        tableView.register(UITableViewCell.self, forCellReuseIdentifier: "row")
        navigationItem.rightBarButtonItem = UIBarButtonItem(barButtonSystemItem: .close, target: self, action: #selector(close))
    }

    @objc private func close() { dismiss(animated: true) }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int { rows.count }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let row = rows[indexPath.row]
        let cell = tableView.dequeueReusableCell(withIdentifier: "row", for: indexPath)
        var content = cell.defaultContentConfiguration()
        content.text = row.title
        content.secondaryText = row.subtitle
        content.textProperties.color = Palette.text
        content.secondaryTextProperties.color = row.tint
        cell.contentConfiguration = content
        cell.accessibilityLabel = row.accessibilityLabel
        return cell
    }

    override func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        let row = rows[indexPath.row]
        dismiss(animated: true) { self.onPick(row) }
    }
}
