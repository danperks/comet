// Agent replies link files the way the desktop opens them: `[name](path)`,
// `![shot](/tmp/shot.png)`, `file:///…` and `zeron-file:` mentions. A tap
// reads the file from the chat's host and previews it here; tapping a raw
// path handed to the system did nothing.

import UIKit

/// A transcript link target that names a file on the chat's host, under the
/// desktop's file-link grammar (`classify_file_link` in
/// `crates/ui/src/workspace_links.rs`): absolute paths read as host files,
/// relative ones resolve in the chat's folder.
struct TranscriptFileLink: Equatable {
    /// Absolute host path, or relative to the chat's folder.
    let path: String
    /// 1-based line from a `:12`, `:12:5`, `:12-20` suffix or `#L12` fragment.
    let line: Int?

    var isAbsolute: Bool { path.hasPrefix("/") }
    var name: String { WorkspacePath.name(of: path) }

    init?(_ target: String) {
        let target = target.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !target.isEmpty else { return nil }

        // Mentions keep their canonical spelling, with no line reference.
        if target.hasPrefix("zeron-file:") {
            let encoded = String(target.dropFirst("zeron-file:".count))
            guard let decoded = Self.percentDecode(encoded), !decoded.isEmpty, !decoded.hasSuffix("/"),
                  !decoded.contains(":"), !decoded.hasPrefix("/"), Self.clean(decoded)
            else { return nil }
            self.path = decoded
            self.line = nil
            return
        }

        let fileURL = target.hasPrefix("file://")
        var raw = Substring(target)
        if fileURL {
            // Only an empty host keeps this a file path, and a query never is one.
            let rest = target.dropFirst("file://".count)
            guard rest.hasPrefix("/"), !rest.contains("?") else { return nil }
            raw = rest
        } else if target.contains("://") || target.hasPrefix("mailto:") {
            return nil
        }

        guard let (afterFragment, fragmentLine) = Self.splitFragment(raw),
              let (bare, suffixLine) = Self.splitSuffix(afterFragment)
        else { return nil }
        let decoded = bare.contains("%") ? (Self.percentDecode(String(bare)) ?? String(bare)) : String(bare)
        guard !decoded.isEmpty, Self.clean(decoded) else { return nil }
        let fileName = WorkspacePath.name(of: decoded)
        if decoded.hasPrefix("/") {
            // `/usr/bin/ls` stays plain text; `file://` needs no extension.
            guard decoded.count > 1, !decoded.hasPrefix("//"), !decoded.hasSuffix("/"),
                  fileURL || fileName.contains(".")
            else { return nil }
        } else {
            guard !fileURL, !decoded.hasPrefix("~"), !Self.hasScheme(decoded), fileName.contains(".") else { return nil }
        }
        self.path = decoded
        self.line = fragmentLine ?? suffixLine
    }

    /// No backslashes, `?`, control characters, or empty, `.` and `..`
    /// segments; one leading `/` marks an absolute path.
    private static func clean(_ path: String) -> Bool {
        guard !path.contains("\\"), !path.contains("?"),
              !path.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) })
        else { return false }
        let parts = path.split(separator: "/", omittingEmptySubsequences: false)
        return parts.enumerated().allSatisfy { index, part in
            !(part.isEmpty && index != 0) && part != "." && part != ".."
        }
    }

    /// `scheme:` at the start means a URL.
    private static func hasScheme(_ path: String) -> Bool {
        guard let first = path.unicodeScalars.first, first.isASCII, CharacterSet.letters.contains(first) else { return false }
        for c in path.unicodeScalars.dropFirst() {
            if c == ":" { return true }
            guard c.isASCII, CharacterSet.alphanumerics.contains(c) || c == "+" || c == "-" || c == "." else { return false }
        }
        return false
    }

    /// `#L12`-style anchors (ranges open at their first line). Another
    /// fragment drops away; `#` before a `/` belongs to the path; line 0 or a
    /// backwards range rejects the whole target.
    private static func splitFragment(_ target: Substring) -> (Substring, Int?)? {
        guard let hash = target.lastIndex(of: "#") else { return (target, nil) }
        let path = target[..<hash]
        let fragment = target[target.index(after: hash)...]
        if fragment.isEmpty { return (path, nil) }
        if fragment.contains("/") { return (target, nil) }
        guard fragment.hasPrefix("L") else { return (path, nil) }
        let parts = fragment.dropFirst().split(separator: "-", maxSplits: 1, omittingEmptySubsequences: false)
        guard let start = lineColumn(parts[0]) else { return (path, nil) }
        if start.line == 0 || start.column == 0 { return nil }
        if parts.count == 2 {
            let endPart = parts[1].hasPrefix("L") ? parts[1].dropFirst() : parts[1]
            guard let end = lineColumn(endPart) else { return (path, nil) }
            if end.line < start.line || end.column == 0 { return nil }
        }
        return (path, start.line)
    }

    /// `12` or `12C5`.
    private static func lineColumn(_ value: Substring) -> (line: Int, column: Int?)? {
        let parts = value.split(separator: "C", maxSplits: 1, omittingEmptySubsequences: false)
        guard let line = UInt32(parts[0]) else { return nil }
        if parts.count == 2 {
            guard let column = UInt32(parts[1]) else { return nil }
            return (Int(line), Int(column))
        }
        return (Int(line), nil)
    }

    /// `path:12`, `path:12:5` and `path:12-20`.
    private static func splitSuffix(_ target: Substring) -> (Substring, Int?)? {
        guard let colon = target.lastIndex(of: ":") else { return (target, nil) }
        let last = target[target.index(after: colon)...]
        let before = target[..<colon]
        if let dash = last.firstIndex(of: "-") {
            guard let start = UInt32(last[..<dash]), let end = UInt32(last[last.index(after: dash)...]) else {
                return (target, nil)
            }
            return start == 0 || end < start ? nil : (before, Int(start))
        }
        if UInt32(last) == 0 { return nil }
        guard let number = UInt32(last), number > 0 else { return (target, nil) }
        if let colon2 = before.lastIndex(of: ":") {
            let middle = before[before.index(after: colon2)...]
            if let line = UInt32(middle), line > 0 { return (before[..<colon2], Int(line)) }
            if UInt32(middle) == 0 { return nil }
        }
        return (before, Int(number))
    }

    private static func percentDecode(_ encoded: String) -> String? {
        var bytes: [UInt8] = []
        var utf8 = Array(encoded.utf8)[...]
        while let byte = utf8.popFirst() {
            if byte == UInt8(ascii: "%") {
                guard utf8.count >= 2, let hex = String(bytes: utf8.prefix(2), encoding: .ascii), let value = UInt8(hex, radix: 16) else {
                    return nil
                }
                bytes.append(value)
                utf8 = utf8.dropFirst(2)
            } else {
                bytes.append(byte)
            }
        }
        return String(bytes: bytes, encoding: .utf8)
    }
}

@MainActor
enum TranscriptFileOpener {
    /// Preview `link` from the host `chatId` runs on, in a sheet over `controller`.
    static func open(_ link: TranscriptFileLink, chatId: String, app: AppModel, from controller: UIViewController) {
        guard let relay = app.hostRelay(forChat: chatId) else {
            Toast.show("Can\u{2019}t reach this chat\u{2019}s device", in: controller.view.window)
            return
        }
        let cwd = app.row(chatId)?.cwd.flatMap { $0.hasPrefix("/") ? $0 : nil }
        let preview = FilePreviewViewController(
            client: WorkspaceFilesClient(relay: relay, chatId: chatId),
            path: link.path,
            checkoutId: nil,
            rootPath: link.isAbsolute ? nil : cwd,
            line: link.line
        )
        let nav = UINavigationController(rootViewController: preview)
        nav.modalPresentationStyle = .pageSheet
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.medium(), .large()]
            sheet.selectedDetentIdentifier = .large
            sheet.prefersGrabberVisible = true
            sheet.prefersEdgeAttachedInCompactHeight = true
        }
        controller.view.endEditing(true)
        controller.present(nav, animated: true)
    }
}
