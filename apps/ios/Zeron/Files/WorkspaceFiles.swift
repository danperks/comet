// A chat's workspace on its host, through the same relay-forwarded RPCs the
// desktop explorer uses (`crates/ui/src/files/client.rs`): directory pages,
// fuzzy file and content search, text and image reads, conflict-checked
// writes, no-replacement moves, deletes, and the file and Git-status watches.
// Every request targets the chat (`chatId`); the host resolves its checkout
// and enforces path containment, symlink and write-conflict checks.

import Foundation

// MARK: Wire types (zeron_proto, camelCase)

enum WorkspaceEntryKind: String, Codable, Hashable {
    case file, directory, symlink
}

struct WorkspaceEntry: Codable, Hashable {
    var mutationRevision: String?
    var path: String
    var name: String
    var kind: WorkspaceEntryKind
    var size: UInt64?
    var modifiedAt: String?
    var ignored: Bool
    var readOnly: Bool

    var isDirectory: Bool { kind == .directory }
}

struct WorkspaceMutationCapabilities: Decodable, Hashable {
    var moveEntry: Bool
    var deleteEntry: Bool

    init(moveEntry: Bool = false, deleteEntry: Bool = false) {
        self.moveEntry = moveEntry
        self.deleteEntry = deleteEntry
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        moveEntry = try c.decodeIfPresent(Bool.self, forKey: .moveEntry) ?? false
        deleteEntry = try c.decodeIfPresent(Bool.self, forKey: .deleteEntry) ?? false
    }

    private enum CodingKeys: String, CodingKey { case moveEntry, deleteEntry }
}

struct WorkspaceDirectoryPage: Decodable {
    var checkoutId: String?
    var mutationCapabilities: WorkspaceMutationCapabilities?
    var directory: String
    var entries: [WorkspaceEntry]
    var nextCursor: String?
    var truncated: Bool
}

struct WorkspaceFileSearchMatch: Decodable, Hashable {
    var path: String
    var name: String
    var kind: WorkspaceEntryKind
    var score: Int64
}

struct WorkspaceContentMatch: Decodable, Hashable {
    var path: String
    /// 1-based.
    var line: UInt64
    /// 0-based UTF-8 byte column of the first match.
    var column: UInt64
    var preview: String
    /// `[start, end)` UTF-8 byte ranges within `preview`.
    var ranges: [[UInt32]]
}

struct WorkspaceContentSearchResult: Decodable {
    var matches: [WorkspaceContentMatch]
    var truncated: Bool
    var indexing: Bool
}

struct WorkspaceFileText: Decodable {
    var checkoutId: String
    var path: String
    var text: String?
    var contentHash: String?
    var size: UInt64
    var modifiedAt: String?
    /// utf8 · utf8Bom · binary · unsupported
    var encoding: String
    /// lf · crlf · mixed · none
    var lineEnding: String?
    var readOnlyReason: String?
    var truncated: Bool

    /// Same rule as the desktop editor: whole UTF-8 text with a hash the
    /// host can check the write against.
    var isEditable: Bool {
        text != nil && contentHash != nil && readOnlyReason == nil && !truncated
            && (encoding == "utf8" || encoding == "utf8Bom")
    }

    var readOnlyMessage: String? {
        switch readOnlyReason {
        case "binary": return "Binary file"
        case "unsupportedEncoding": return "Unsupported text encoding"
        case "mixedLineEndings": return "Mixed line endings — read only"
        case "symlink": return "Symbolic link — read only"
        case "tooLarge": return "Too large to edit"
        case "permissionDenied": return "No permission to write"
        case "notRegularFile": return "Not a regular file"
        case "outsideWorkspace": return "Outside the workspace — read only"
        case .some(let other): return other
        case nil: return truncated ? "Preview truncated — read only" : nil
        }
    }
}

struct WorkspaceFileWriteResult: Decodable {
    var path: String
    var contentHash: String
    var size: UInt64
    var modifiedAt: String?
}

enum WriteWorkspaceFileOutcome: Decodable {
    case written(WorkspaceFileWriteResult)
    case conflict(reason: String, currentContentHash: String?)

    private enum CodingKeys: String, CodingKey { case status, file, reason, currentContentHash }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .status) {
        case "written":
            self = .written(try c.decode(WorkspaceFileWriteResult.self, forKey: .file))
        default:
            self = .conflict(reason: try c.decodeIfPresent(String.self, forKey: .reason) ?? "changed",
                             currentContentHash: try c.decodeIfPresent(String.self, forKey: .currentContentHash))
        }
    }
}

struct WorkspaceFileChange: Decodable, Hashable {
    var operationId: String?
    /// created · modified · removed · renamed
    var kind: String
    var path: String
    var oldPath: String?
}

struct WorkspaceFileChanges: Decodable {
    var sequence: UInt64
    var resyncRequired: Bool
    var changes: [WorkspaceFileChange]
}

enum WorkspaceMutationOutcome: Decodable {
    case applied(change: WorkspaceFileChange, entry: WorkspaceEntry?)
    case rejected(reason: String, message: String)

    private enum CodingKeys: String, CodingKey { case status, change, entry, reason, message }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .status) {
        case "applied":
            self = .applied(change: try c.decode(WorkspaceFileChange.self, forKey: .change),
                            entry: try c.decodeIfPresent(WorkspaceEntry.self, forKey: .entry))
        default:
            self = .rejected(reason: try c.decodeIfPresent(String.self, forKey: .reason) ?? "unsupported",
                             message: try c.decodeIfPresent(String.self, forKey: .message) ?? "The device refused the change.")
        }
    }
}

struct GitFileStatus: Decodable {
    var path: String
    var oldPath: String?
    var index: String
    var worktree: String
}

struct CheckoutGitStatus: Decodable {
    var checkoutId: String
    var revision: String
    var complete: Bool
    var files: [GitFileStatus]
}

struct WorkspaceGitStatusFrame: Decodable {
    var status: CheckoutGitStatus?
}

private struct WorkspaceImageChunk: Decodable {
    var checkoutId: String
    var contentHash: String
    var mimeType: String
    var data: String
    var nextOffset: Int
    var size: Int
    var done: Bool
}

/// `MAX_WORKSPACE_IMAGE_BYTES` / `WORKSPACE_IMAGE_CHUNK_BYTES` (zeron_proto).
private let maxWorkspaceImageBytes = 8 * 1024 * 1024
private let workspaceImageChunkBytes = 384 * 1024

/// Extensions the host's `ReadWorkspaceImage` serves (SVG previews as text).
let workspaceImageExtensions: Set<String> = ["png", "ico", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff"]

// MARK: Git decorations (desktop `files/git_status.rs`)

enum GitDecoration: Int, Comparable {
    case untracked, added, modified, renamed, deleted, conflict

    static func < (a: GitDecoration, b: GitDecoration) -> Bool { a.rawValue < b.rawValue }

    init(_ file: GitFileStatus) {
        let states = [file.index, file.worktree]
        if states.contains("unmerged") || (file.index == "added" && file.worktree == "added") || (file.index == "deleted" && file.worktree == "deleted") {
            self = .conflict
        } else if states.contains("deleted") && states.contains("untracked") {
            self = .modified
        } else if states.contains("deleted") {
            self = .deleted
        } else if states.contains(where: { $0 == "renamed" || $0 == "copied" }) {
            self = .renamed
        } else if states.contains(where: { $0 == "modified" || $0 == "typeChanged" }) {
            self = .modified
        } else if states.contains("untracked") {
            self = .untracked
        } else {
            self = .added
        }
    }

    var letter: String {
        switch self {
        case .untracked: "U"
        case .added: "A"
        case .modified: "M"
        case .renamed: "R"
        case .deleted: "D"
        case .conflict: "!"
        }
    }
}

struct GitDecorations: Equatable {
    var files: [String: GitDecoration] = [:]
    var directories: [String: GitDecoration] = [:]

    init() {}

    init(_ status: CheckoutGitStatus) {
        guard status.complete else { return }
        for file in status.files where WorkspacePath.isValid(file.path) {
            let value = GitDecoration(file)
            files[file.path] = value
            for path in [file.path, file.oldPath].compactMap({ $0 }) where WorkspacePath.isValid(path) {
                var parent = WorkspacePath.parent(of: path)
                while let dir = parent {
                    directories[dir] = max(directories[dir] ?? value, value)
                    parent = WorkspacePath.parent(of: dir)
                }
            }
        }
    }

    func decoration(for entry: WorkspaceEntry) -> GitDecoration? {
        entry.isDirectory ? directories[entry.path] : files[entry.path]
    }
}

// MARK: Paths (workspace-relative, `/`-separated, "" = root)

enum WorkspacePath {
    /// Parent directory; "" for a top-level entry; nil for the root.
    static func parent(of path: String) -> String? {
        guard !path.isEmpty else { return nil }
        guard let slash = path.lastIndex(of: "/") else { return "" }
        return String(path[..<slash])
    }

    static func name(of path: String) -> String {
        path.split(separator: "/").last.map(String.init) ?? path
    }

    static func join(_ directory: String, _ name: String) -> String {
        directory.isEmpty ? name : directory + "/" + name
    }

    /// `path` is `ancestor` or inside it.
    static func contains(_ ancestor: String, _ path: String) -> Bool {
        ancestor.isEmpty || path == ancestor || path.hasPrefix(ancestor + "/")
    }

    static func isValid(_ path: String) -> Bool {
        !path.isEmpty && !path.hasPrefix("/") && path.split(separator: "/", omittingEmptySubsequences: false).allSatisfy { !$0.isEmpty && $0 != "." && $0 != ".." }
    }

    /// Entries whose ancestor is also in the set travel with it (desktop
    /// "selection roots"), in the given order.
    static func roots(_ entries: [WorkspaceEntry]) -> [WorkspaceEntry] {
        entries.filter { entry in
            !entries.contains { other in other.path != entry.path && other.isDirectory && entry.path.hasPrefix(other.path + "/") }
        }
    }

    static func ext(_ path: String) -> String {
        (name(of: path) as NSString).pathExtension.lowercased()
    }
}

// MARK: Client

/// Workspace file RPCs for one chat, on the chat's host.
struct WorkspaceFilesClient {
    let relay: HostRelay
    let chatId: String

    /// Pages followed automatically before the list offers "Show more".
    static let autoPages = 10

    private func params(_ extra: [String: Any] = [:]) -> [String: Any] {
        var p: [String: Any] = ["chatId": chatId]
        for (k, v) in extra { p[k] = v }
        return p
    }

    /// One directory, following cursors up to `pages` pages.
    func listDirectory(_ directory: String, includeIgnored: Bool, cursor: String? = nil, pages: Int = autoPages) async throws -> WorkspaceDirectoryPage {
        var request = params(["directory": directory, "includeIgnored": includeIgnored])
        if let cursor { request["cursor"] = cursor }
        var page: WorkspaceDirectoryPage = try await relay.call(method: "ListWorkspaceDirectory", params: request)
        var seen = Set<String>()
        var fetched = 1
        while fetched < pages, let next = page.nextCursor, seen.insert(next).inserted {
            request["cursor"] = next
            let more: WorkspaceDirectoryPage = try await relay.call(method: "ListWorkspaceDirectory", params: request)
            guard more.checkoutId == page.checkoutId else {
                throw RelayError.rpc("The workspace changed while it was listed.")
            }
            page.entries += more.entries
            page.nextCursor = more.nextCursor
            page.truncated = more.truncated
            fetched += 1
        }
        return page
    }

    func search(_ query: String, includeIgnored: Bool, limit: Int = 200) async throws -> [WorkspaceFileSearchMatch] {
        try await relay.call(method: "SearchWorkspaceFiles", params: params(["query": query, "includeIgnored": includeIgnored, "limit": limit]))
    }

    func searchContent(_ query: String, limit: Int = 100) async throws -> WorkspaceContentSearchResult {
        try await relay.call(method: "SearchWorkspaceContent", params: params(["query": query, "limit": limit]))
    }

    /// Start the host's search index so the first query finds it built (a
    /// hint: failures, older hosts included, are ignored).
    func warmSearch() async {
        struct Ignored: Decodable {}
        _ = try? await relay.call(method: "WarmWorkspaceSearch", params: params()) as Ignored
    }

    func readFile(_ path: String) async throws -> WorkspaceFileText {
        try await relay.call(method: "ReadWorkspaceFile", params: params(["path": path]))
    }

    /// Chunked image read, checked like the desktop's: identity, hash, size
    /// and offsets must agree across chunks.
    func readImage(_ path: String, checkoutId: String) async throws -> (mimeType: String, data: Data) {
        var request = params(["path": path, "expectedCheckoutId": checkoutId, "offset": 0])
        var bytes = Data()
        var hash: String?
        var mime: String?
        var size: Int?
        for _ in 0...(maxWorkspaceImageBytes / workspaceImageChunkBytes) {
            let chunk: WorkspaceImageChunk = try await relay.call(method: "ReadWorkspaceImage", params: request)
            guard chunk.checkoutId == checkoutId, !chunk.contentHash.isEmpty, chunk.size <= maxWorkspaceImageBytes,
                  hash.map({ $0 == chunk.contentHash }) ?? true, mime.map({ $0 == chunk.mimeType }) ?? true,
                  size.map({ $0 == chunk.size }) ?? true,
                  let part = Data(base64Encoded: chunk.data), !part.isEmpty,
                  bytes.count + part.count == chunk.nextOffset, chunk.nextOffset <= chunk.size,
                  chunk.done == (chunk.nextOffset == chunk.size)
            else { throw RelayError.rpc("The image changed while it was read.") }
            bytes.append(part)
            if chunk.done { return (chunk.mimeType, bytes) }
            request["offset"] = chunk.nextOffset
            request["expectedContentHash"] = chunk.contentHash
            hash = chunk.contentHash
            mime = chunk.mimeType
            size = chunk.size
        }
        throw RelayError.rpc("The image is too large to preview.")
    }

    /// Text is LF-separated; the host writes CRLF files back as CRLF.
    func writeFile(_ file: WorkspaceFileText, text: String) async throws -> WriteWorkspaceFileOutcome {
        try await relay.call(method: "WriteWorkspaceFile", params: params([
            "expectedCheckoutId": file.checkoutId,
            "path": file.path,
            "text": text,
            "expectedContentHash": file.contentHash ?? "",
            "encoding": file.encoding == "utf8Bom" ? "utf8Bom" : "utf8",
            "lineEnding": file.lineEnding == "crlf" ? "crlf" : "lf",
        ]))
    }

    /// Rename and move: one no-replacement operation.
    func move(_ entry: WorkspaceEntry, to destination: String, checkoutId: String) async throws -> WorkspaceMutationOutcome {
        try await relay.call(method: "MoveWorkspaceEntry", params: params([
            "operationId": UUID().uuidString.lowercased(),
            "expectedCheckoutId": checkoutId,
            "sourcePath": entry.path,
            "destinationPath": destination,
            "expectedSourceRevision": entry.mutationRevision ?? "",
            "expectedKind": entry.kind.rawValue,
        ]))
    }

    func delete(_ entry: WorkspaceEntry, checkoutId: String) async throws -> WorkspaceMutationOutcome {
        try await relay.call(method: "DeleteWorkspaceEntry", params: params([
            "operationId": UUID().uuidString.lowercased(),
            "expectedCheckoutId": checkoutId,
            "path": entry.path,
            "expectedSourceRevision": entry.mutationRevision ?? "",
            "expectedKind": entry.kind.rawValue,
            "recursive": entry.isDirectory,
        ]))
    }

    func watchFiles() async throws -> AsyncThrowingStream<WorkspaceFileChanges, Error> {
        try await relay.stream(method: "WatchWorkspaceFiles", params: params())
    }

    func watchGitStatus() async throws -> AsyncThrowingStream<WorkspaceGitStatusFrame, Error> {
        try await relay.stream(method: "WatchWorkspaceGitStatus", params: params())
    }
}

extension WorkspaceMutationOutcome {
    /// Rejections in the desktop explorer's words.
    static func message(reason: String, fallback: String) -> String {
        switch reason {
        case "destinationExists": return "Something with that name already exists."
        case "sourceMissing": return "It no longer exists on the device."
        case "sourceChanged", "workspaceChanged": return "It changed on the device. The list was refreshed — try again."
        case "invalidDestination": return "It can't be moved there."
        case "invalidPath": return "That name isn't allowed."
        case "permissionDenied": return "The device doesn't allow that change."
        case "busy": return "The device is busy with another change. Try again."
        case "partialFailure": return "Only part of it was deleted. The list was refreshed."
        default: return fallback
        }
    }
}

extension UInt64 {
    var byteLabel: String { ByteCountFormatter.string(fromByteCount: Int64(clamping: self), countStyle: .file) }
}
