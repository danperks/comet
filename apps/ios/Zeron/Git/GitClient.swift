// A chat's Git checkout on its host, through the relay-forwarded RPCs the
// desktop's right-pane Diffs and History surfaces use (crates/ui/src/
// changes.rs, history.rs): scoped diff captures, the branch list, paged and
// searched commit history, Fetch all, and Discard changes. Every request
// names the chat's checkout folder (`cwd`); the host resolves the repository.

import Foundation

// MARK: Wire types (zeron_proto, camelCase)

struct GitDiffFileSummary: Decodable, Hashable {
    var path: String
    var oldPath: String?
    /// Git's status word: added, modified, deleted, renamed, untracked…
    var status: String
    var additions: UInt32
    var deletions: UInt32
    var binary: Bool

    private enum CodingKeys: String, CodingKey { case path, oldPath, status, additions, deletions, binary }

    init(path: String, oldPath: String? = nil, status: String, additions: UInt32, deletions: UInt32, binary: Bool = false) {
        self.path = path
        self.oldPath = oldPath
        self.status = status
        self.additions = additions
        self.deletions = deletions
        self.binary = binary
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = try c.decode(String.self, forKey: .path)
        oldPath = try c.decodeIfPresent(String.self, forKey: .oldPath)
        status = try c.decode(String.self, forKey: .status)
        additions = try c.decode(UInt32.self, forKey: .additions)
        deletions = try c.decode(UInt32.self, forKey: .deletions)
        binary = try c.decodeIfPresent(Bool.self, forKey: .binary) ?? false
    }
}

struct GitCheckoutDiff: Decodable {
    var checkoutId: String
    var deviceId: String
    var cwd: String
    var patch: String
    var files: [GitDiffFileSummary]
    var additions: UInt32
    var deletions: UInt32
    /// The patch hit the host's byte cap; some files carry no hunks.
    var truncated: Bool
    var checksum: String

    var isClean: Bool { files.isEmpty && patch.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
}

enum GitRefKind: String, Decodable {
    case branch, remote, tag
}

struct GitRef: Decodable, Hashable {
    var kind: GitRefKind
    var label: String
}

struct GitCommit: Decodable, Hashable {
    var sha: String
    var parentShas: [String]
    var subject: String
    var authorName: String
    var authorEmail: String
    var authoredAt: String
    var refs: [GitRef]

    private enum CodingKeys: String, CodingKey { case sha, parentShas, subject, authorName, authorEmail, authoredAt, refs }

    init(sha: String, parentShas: [String] = [], subject: String, authorName: String = "", authorEmail: String = "", authoredAt: String = "", refs: [GitRef] = []) {
        self.sha = sha
        self.parentShas = parentShas
        self.subject = subject
        self.authorName = authorName
        self.authorEmail = authorEmail
        self.authoredAt = authoredAt
        self.refs = refs
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        sha = try c.decode(String.self, forKey: .sha)
        parentShas = try c.decodeIfPresent([String].self, forKey: .parentShas) ?? []
        subject = try c.decode(String.self, forKey: .subject)
        authorName = try c.decodeIfPresent(String.self, forKey: .authorName) ?? ""
        authorEmail = try c.decodeIfPresent(String.self, forKey: .authorEmail) ?? ""
        authoredAt = try c.decodeIfPresent(String.self, forKey: .authoredAt) ?? ""
        refs = try c.decodeIfPresent([GitRef].self, forKey: .refs) ?? []
    }

    var shortSha: String { String(sha.prefix(7)) }
}

struct GitHistoryComparison: Decodable, Hashable {
    var base: String
    var ahead: Int
    var behind: Int
}

struct GitHistoryPage: Decodable {
    var commits: [GitCommit]
    var headSha: String?
    var nextCursor: Int?
    var totalCount: Int?
    var comparison: GitHistoryComparison?
}

/// What a Diffs screen compares, as `GetCheckoutDiff`'s `mode`.
enum GitDiffScope: Hashable {
    /// Uncommitted changes against HEAD.
    case workingTree
    /// Everything the branch adds over merge-base(base, HEAD), working tree included.
    case branch(base: String?)
    /// Changes since the chat's latest turn started.
    case latestTurn
    /// One commit's own changes (parent vs commit).
    case commit(GitCommit)

    var mode: String {
        switch self {
        case .workingTree: return "workingTree"
        case .branch: return "branch"
        case .latestTurn: return "turn"
        case .commit: return "commit"
        }
    }

    /// The desktop's scope menu labels.
    var label: String {
        switch self {
        case .workingTree: return "Working tree"
        case .branch: return "Branch changes"
        case .latestTurn: return "Latest turn"
        case .commit(let commit): return commit.shortSha
        }
    }
}

// MARK: Client

struct GitClient {
    let relay: HostRelay
    let chatId: String
    /// The chat's checkout folder on its host.
    let cwd: String

    func diff(_ scope: GitDiffScope) async throws -> GitCheckoutDiff {
        var params: [String: Any] = ["cwd": cwd, "mode": scope.mode, "chatId": chatId]
        switch scope {
        case .branch(let base):
            if let base { params["baseRef"] = base }
        case .commit(let commit):
            params["commitSha"] = commit.sha
        case .workingTree, .latestTurn:
            break
        }
        return try await relay.call(method: "GetCheckoutDiff", params: params)
    }

    /// Local branches, the repository's default branch first.
    func branches() async throws -> [String] {
        try await relay.call(method: "ListBranches", params: ["repoPath": cwd])
    }

    func history(cursor: Int, limit: Int = 100) async throws -> GitHistoryPage {
        try await relay.call(method: "ListGitHistory", params: ["cwd": cwd, "cursor": cursor, "limit": limit])
    }

    func searchHistory(_ query: String, cursor: Int, limit: Int = 100) async throws -> GitHistoryPage {
        try await relay.call(method: "SearchGitHistory", params: ["cwd": cwd, "query": query, "cursor": cursor, "limit": limit])
    }

    /// Updates remote-tracking refs; HEAD, the index and files stay put.
    func fetchAll() async throws {
        let _: Ignored = try await relay.call(method: "FetchAll", params: ["repoPath": cwd])
    }

    /// Restores the chat's checkout to HEAD and removes untracked files. The
    /// host refuses when the checkout changed since `checksum` or an agent is
    /// working in it.
    func discardWorkingTree(checkoutId: String, checksum: String) async throws {
        let _: Ignored = try await relay.call(method: "DiscardWorkingTree", params: [
            "chatId": chatId, "checkoutId": checkoutId, "expectedChecksum": checksum,
        ])
    }

    private struct Ignored: Decodable {}
}

/// The comparison base the branch scope preselects: the default branch, or
/// main/master when the default is the checked-out branch itself (the
/// desktop's `default_base_ref`).
enum GitBaseRef {
    static func preferred(_ branches: [String], current: String?) -> String? {
        guard let first = branches.first else { return nil }
        if current != first { return first }
        for name in ["main", "master", "origin/main", "origin/master"] where name != current && branches.contains(name) {
            return name
        }
        return branches.first { $0 != current }
    }
}

// MARK: Unified diff

struct GitDiffLine: Hashable {
    enum Kind: Hashable { case context, added, removed, hunk, note }
    var kind: Kind
    var text: String
    var oldLine: Int?
    var newLine: Int?
}

struct GitFilePatch: Hashable {
    var path: String
    var oldPath: String?
    var binary = false
    var lines: [GitDiffLine] = []
}

/// Splits a multi-file `git diff` patch into per-file hunks with line numbers.
enum UnifiedDiff {
    static func parse(_ patch: String) -> [GitFilePatch] {
        var files: [GitFilePatch] = []
        var current: GitFilePatch?
        var inHunk = false
        var oldLine = 0
        var newLine = 0

        func flush() {
            if let current { files.append(current) }
            current = nil
        }

        for raw in patch.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = raw.hasSuffix("\r") ? String(raw.dropLast()) : String(raw)
            if line.hasPrefix("diff --git ") {
                flush()
                current = GitFilePatch(path: headerPath(line) ?? "")
                inHunk = false
                continue
            }
            guard current != nil else { continue }
            if line.hasPrefix("@@") {
                let (old, new) = hunkStarts(line)
                oldLine = old
                newLine = new
                inHunk = true
                current?.lines.append(GitDiffLine(kind: .hunk, text: line))
                continue
            }
            if !inHunk {
                if line.hasPrefix("+++ ") {
                    if let path = strip(String(line.dropFirst(4)), prefix: "b/") { current?.path = path }
                } else if line.hasPrefix("--- ") {
                    if let path = strip(String(line.dropFirst(4)), prefix: "a/"), path != current?.path { current?.oldPath = path }
                } else if line.hasPrefix("rename from ") {
                    current?.oldPath = String(line.dropFirst("rename from ".count))
                } else if line.hasPrefix("rename to ") {
                    current?.path = String(line.dropFirst("rename to ".count))
                } else if line.hasPrefix("Binary files ") || line == "GIT binary patch" {
                    current?.binary = true
                }
                continue
            }
            if line.hasPrefix("+") {
                current?.lines.append(GitDiffLine(kind: .added, text: String(line.dropFirst()), newLine: newLine))
                newLine += 1
            } else if line.hasPrefix("-") {
                current?.lines.append(GitDiffLine(kind: .removed, text: String(line.dropFirst()), oldLine: oldLine))
                oldLine += 1
            } else if line.hasPrefix(" ") {
                current?.lines.append(GitDiffLine(kind: .context, text: String(line.dropFirst()), oldLine: oldLine, newLine: newLine))
                oldLine += 1
                newLine += 1
            } else if line.hasPrefix("\\") {
                current?.lines.append(GitDiffLine(kind: .note, text: String(line.dropFirst()).trimmingCharacters(in: .whitespaces)))
            } else if line.isEmpty {
                // The patch's trailing newline, or a blank context line some tools emit without its space.
                continue
            } else {
                inHunk = false
            }
        }
        flush()
        return files
    }

    /// `diff --git a/x b/y` → `y` (the header quotes paths with odd characters).
    private static func headerPath(_ line: String) -> String? {
        let rest = line.dropFirst("diff --git ".count)
        guard let range = rest.range(of: " b/", options: .backwards) else { return nil }
        return String(rest[range.upperBound...])
    }

    private static func strip(_ path: String, prefix: String) -> String? {
        if path == "/dev/null" { return nil }
        var path = path
        if path.hasPrefix("\""), path.hasSuffix("\""), path.count >= 2 { path = String(path.dropFirst().dropLast()) }
        return path.hasPrefix(prefix) ? String(path.dropFirst(prefix.count)) : path
    }

    /// `@@ -12,7 +12,9 @@ …` → (12, 12).
    private static func hunkStarts(_ line: String) -> (Int, Int) {
        var old = 0
        var new = 0
        for token in line.split(separator: " ").dropFirst().prefix(2) {
            let digits = token.dropFirst().prefix { $0.isNumber }
            if token.hasPrefix("-") { old = Int(digits) ?? 0 }
            if token.hasPrefix("+") { new = Int(digits) ?? 0 }
        }
        return (old, new)
    }
}
