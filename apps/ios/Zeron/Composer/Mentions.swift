import UIKit

/// `@file` mentions: the composer shows `@name` tokens; on send they become
/// the canonical `[name](zeron-file:path)` links the host resolves.
struct MentionIndex {
    private(set) var tokens: [String: FileMatch] = [:]
    /// `@Title` tokens for chats (ChatMentions.swift).
    var chatTokens: [String: ChatMentionCandidate] = [:]

    /// Token for a file, disambiguated by parent folder on basename clashes.
    mutating func token(for file: FileMatch) -> String {
        let parts = file.path.trimmingCharacters(in: CharacterSet(charactersIn: "/")).split(separator: "/")
        var token = "@" + (parts.last.map(String.init) ?? file.path)
        if let existing = tokens[token], existing.path != file.path, parts.count > 1 {
            token = "@" + parts.suffix(2).joined(separator: "/")
        }
        tokens[token] = file
        return token
    }

    /// Replace live tokens with canonical links; forget tokens no longer present.
    func encode(_ text: String) -> String {
        var out = ChatMentions.encode(text, tokens: chatTokens)
        for (token, file) in tokens.sorted(by: { $0.key.count > $1.key.count }) where out.contains(token) {
            out = out.replacingOccurrences(of: token, with: fileMentionLink(path: file.path, isDir: file.isDir))
        }
        return out
    }

    mutating func reset() {
        tokens.removeAll()
        chatTokens.removeAll()
    }

    /// The `@query` being typed at `cursor`, if any (no whitespace inside).
    static func activeQuery(in text: String, cursor: Int) -> (range: NSRange, query: String)? {
        let ns = text as NSString
        guard cursor <= ns.length else { return nil }
        var i = cursor - 1
        while i >= 0 {
            let c = ns.character(at: i)
            if c == 64 /* @ */ {
                let before = i > 0 ? ns.character(at: i - 1) : 32
                guard before == 32 || before == 10 else { return nil }
                let range = NSRange(location: i, length: cursor - i)
                return (range, ns.substring(with: NSRange(location: i + 1, length: cursor - i - 1)))
            }
            if c == 32 || c == 10 { return nil }
            i -= 1
        }
        return nil
    }
}

/// Glass list of matching chats and files above the composer. It shows
/// three and a half rows and scrolls for the rest, so it never climbs under
/// the navigation bar (where its top rows couldn't be tapped).
final class MentionSuggestions: UIView {
    var onPick: ((FileMatch) -> Void)?
    var onPickChat: ((ChatMentionCandidate) -> Void)?
    private let card = Glass.surface(radius: 18)
    private let scroll = RowScrollView()
    private let stack = UIStackView()
    private(set) var files: [FileMatch] = []
    /// Rows shown before scrolling; the half row says there's more.
    static let visibleRows: CGFloat = 3.5
    private var maxHeight: NSLayoutConstraint!

    override init(frame: CGRect) {
        super.init(frame: frame)
        card.translatesAutoresizingMaskIntoConstraints = false
        addSubview(card)
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.showsHorizontalScrollIndicator = false
        scroll.alwaysBounceVertical = false
        scroll.contentInset = UIEdgeInsets(top: 4, left: 0, bottom: 4, right: 0)
        scroll.accessibilityIdentifier = "mention-list"
        card.contentView.addSubview(scroll)
        stack.axis = .vertical
        stack.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)
        // Fit the rows, up to `maxHeight`; past it the list scrolls. Below the
        // rows' compression resistance (750): at a tie the solver squashes
        // rows to fit, and they draw on top of each other.
        let fit = scroll.heightAnchor.constraint(equalTo: stack.heightAnchor, constant: 8)
        fit.priority = .defaultHigh - 1
        maxHeight = scroll.heightAnchor.constraint(lessThanOrEqualToConstant: 200)
        NSLayoutConstraint.activate([
            card.topAnchor.constraint(equalTo: topAnchor),
            card.leadingAnchor.constraint(equalTo: leadingAnchor),
            card.trailingAnchor.constraint(equalTo: trailingAnchor),
            card.bottomAnchor.constraint(equalTo: bottomAnchor),
            scroll.topAnchor.constraint(equalTo: card.contentView.topAnchor),
            scroll.leadingAnchor.constraint(equalTo: card.contentView.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: card.contentView.trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: card.contentView.bottomAnchor),
            stack.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            stack.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor),
            stack.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            stack.widthAnchor.constraint(equalTo: scroll.frameLayoutGuide.widthAnchor),
            fit,
            maxHeight,
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Chats sit above files, as on desktop.
    func show(_ files: [FileMatch], chats: [ChatMentionCandidate] = []) {
        self.files = Array(files.prefix(5))
        stack.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for (i, chat) in chats.prefix(ChatMentions.menuLimit).enumerated() {
            stack.addArrangedSubview(ChatMentions.row(chat, index: i) { [weak self] in self?.onPickChat?(chat) })
        }
        for (i, file) in self.files.enumerated() {
            var c = UIButton.Configuration.plain()
            let name = file.path.split(separator: "/").last.map(String.init) ?? file.path
            let dir = file.path.components(separatedBy: "/").dropLast().joined(separator: "/")
            c.image = UIImage(systemName: file.isDir ? "folder" : "doc.text", withConfiguration: UIImage.SymbolConfiguration(pointSize: 13, weight: .medium))
            c.imagePadding = 10
            c.baseForegroundColor = Palette.text
            var title = AttributedString(name)
            title.font = Fonts.ui(.sansMedium, 15)
            c.attributedTitle = title
            if !dir.isEmpty {
                var sub = AttributedString(dir)
                sub.font = Fonts.ui(.mono, 11.5)
                sub.foregroundColor = Palette.tertiary
                c.attributedSubtitle = sub
            }
            c.titleAlignment = .leading
            c.contentInsets = NSDirectionalEdgeInsets(top: 8, leading: 14, bottom: 8, trailing: 14)
            let b = UIButton(configuration: c, primaryAction: UIAction { [weak self] _ in self?.onPick?(file) })
            b.contentHorizontalAlignment = .leading
            b.accessibilityIdentifier = "mention-\(i)"
            stack.addArrangedSubview(b)
        }
        // Rows differ in height (a path line or not): cap at the first three
        // and a half as they'll actually draw.
        let heights = stack.arrangedSubviews.map {
            $0.systemLayoutSizeFitting(UIView.layoutFittingCompressedSize).height
        }
        let whole = Int(Self.visibleRows)
        var cap = heights.prefix(whole).reduce(0, +)
        if heights.count > whole { cap += heights[whole] * (Self.visibleRows - CGFloat(whole)) }
        maxHeight.constant = cap + 8
        scroll.contentOffset = CGPoint(x: 0, y: -scroll.contentInset.top)
        if heights.count > whole { scroll.flashScrollIndicators() }
    }
}

/// A list of button rows that still scrolls when a drag starts on a row:
/// by default a scroll view won't cancel a control's touch.
private final class RowScrollView: UIScrollView {
    override func touchesShouldCancel(in view: UIView) -> Bool { true }
}
