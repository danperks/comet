// `@` chat mentions, the phone's side of crates/proto/src/chat_mentions.rs.
// On the wire a mention is `[Title](zeron-chat:<id>)`, the link the desktop
// sends; the chat's agent reads that chat with `read_chat`. The draft shows
// `@Title`, and `MentionIndex.encode` expands it into the link on send.

import UIKit

/// One chat the `@` menu offers.
struct ChatMentionCandidate: Hashable {
    var id: String
    /// Flattened by `ChatMentions.title`, so the token and the link agree.
    var title: String
    /// Space and age, under the title.
    var detail: String
}

enum ChatMentions {
    static let scheme = "zeron-chat:"
    static let untitled = "Untitled chat"
    static let titleMax = 60
    /// A long history must not push the files off the menu.
    static let menuLimit = 5

    /// One short line, cut at a word boundary (`chat_mention_title`).
    static func title(_ raw: String?) -> String {
        let flat = (raw ?? "").split(whereSeparator: \.isWhitespace).joined(separator: " ")
        if flat.isEmpty { return untitled }
        if flat.count <= titleMax { return flat }
        let cut = String(flat.prefix(titleMax))
        var trimmed = cut
        // Only a boundary that keeps most of the budget: one long word would
        // otherwise collapse to nothing.
        if let space = cut.lastIndex(of: " "), cut.distance(from: cut.startIndex, to: space) >= titleMax / 2 {
            trimmed = String(cut[..<space])
        }
        while trimmed.last?.isWhitespace == true { trimmed.removeLast() }
        return trimmed + "…"
    }

    /// `chat_mention_link`, byte for byte.
    static func link(id: String, title: String) -> String {
        let label = Self.title(title)
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "[", with: "\\[")
            .replacingOccurrences(of: "]", with: "\\]")
            .replacingOccurrences(of: "`", with: "\\`")
        return "[\(label)](\(scheme)\(id))"
    }

    /// Live chat tokens in `text` replaced by their links, longest first so a
    /// title that prefixes another cannot claim it.
    static func encode(_ text: String, tokens: [String: ChatMentionCandidate]) -> String {
        var out = text
        for (token, chat) in tokens.sorted(by: { $0.key.count > $1.key.count }) where out.contains(token) {
            out = out.replacingOccurrences(of: token, with: link(id: chat.id, title: chat.title))
        }
        return out
    }

    /// The chats `query` could mean, in the session search's order, without
    /// the chat being written in, archived chats, or other chats' workers.
    static func candidates(app: AppModel, query: String, excluding current: String?) -> [ChatMentionCandidate] {
        var out: [ChatMentionCandidate] = []
        for vm in app.search(query) where vm.id != current {
            guard let row = app.row(vm.id), !row.archived, row.parentChatId == nil else { continue }
            let space = vm.hasProject ? vm.projectName : "Home"
            out.append(ChatMentionCandidate(id: vm.id, title: title(vm.title), detail: "\(space) · \(vm.timeLabel)"))
            if out.count == menuLimit { break }
        }
        return out
    }

    /// A menu row, styled like the file rows beneath it.
    static func row(_ chat: ChatMentionCandidate, index: Int, action: @escaping () -> Void) -> UIButton {
        var c = UIButton.Configuration.plain()
        c.image = UIImage(systemName: "bubble.left", withConfiguration: UIImage.SymbolConfiguration(pointSize: 13, weight: .medium))
        c.imagePadding = 10
        c.baseForegroundColor = Palette.text
        var title = AttributedString(chat.title)
        title.font = Fonts.ui(.sansMedium, 15)
        c.attributedTitle = title
        var sub = AttributedString(chat.detail)
        sub.font = Fonts.ui(.sans, 11.5)
        sub.foregroundColor = Palette.tertiary
        c.attributedSubtitle = sub
        c.titleAlignment = .leading
        c.titleLineBreakMode = .byTruncatingTail
        c.contentInsets = NSDirectionalEdgeInsets(top: 8, leading: 14, bottom: 8, trailing: 14)
        let b = UIButton(configuration: c, primaryAction: UIAction { _ in action() })
        b.contentHorizontalAlignment = .leading
        b.accessibilityIdentifier = "chat-mention-\(index)"
        return b
    }
}

extension MentionIndex {
    /// Token for a chat; a second chat with the same title gets a number.
    mutating func token(for chat: ChatMentionCandidate) -> String {
        var token = "@" + chat.title
        var n = 2
        while let existing = chatTokens[token], existing.id != chat.id {
            token = "@\(chat.title) (\(n))"
            n += 1
        }
        chatTokens[token] = chat
        return token
    }

    var allTokens: [String] { Array(tokens.keys) + Array(chatTokens.keys) }
}
