// The `/` menu — the phone's shape of the desktop composer's slash popup.
// The core decides (`CoreClient.slashMenu`, crates/client/src/slash.rs): the
// token under the caret, the rows that match it, and the draft after a pick;
// the agent's commands come from the chat's host (`ListCommands`), asked the
// first time a `/` is typed. This paints the rows above the composer and
// writes the pick back into the box; the ordinary send carries `/name` to
// the agent verbatim.

import UIKit

@MainActor
final class SlashMenuPresenter {
    private weak var controller: UIViewController?
    private weak var composer: ComposerBar?
    private let source: SlashMenuSource
    private var observers: [NSObjectProtocol] = []
    private var card: SlashMenuCard?
    private var loading: Task<Void, Never>?
    /// The agent was asked while this token was up; a failed ask is retried
    /// only once the menu closes and a new `/` opens it.
    private var askedForToken = false

    static func attach(_ controller: UIViewController, chatId: String, app: AppModel, composer: ComposerBar) {
        guard !app.isDemo, let client = app.client else { return }
        let presenter = SlashMenuPresenter(controller, composer: composer, source: client.slashMenu(chatId: chatId))
        ZeronSessionHooks.keep(presenter, aliveWith: controller)
    }

    private init(_ controller: UIViewController, composer: ComposerBar, source: SlashMenuSource) {
        self.controller = controller
        self.composer = composer
        self.source = source
        let center = NotificationCenter.default
        for name in [UITextView.textDidChangeNotification, UITextView.textDidBeginEditingNotification] {
            observers.append(center.addObserver(forName: name, object: composer.textView, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.refresh() }
            })
        }
        // Sending puts the keyboard away; the cleared box posts no change.
        observers.append(center.addObserver(forName: UITextView.textDidEndEditingNotification, object: composer.textView, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.show(nil) }
        })
    }

    deinit {
        observers.forEach(NotificationCenter.default.removeObserver)
        loading?.cancel()
    }

    private var caret: UInt32? {
        guard let view = composer?.textView, view.selectedRange.length == 0 else { return nil }
        return UInt32(view.selectedRange.location)
    }

    private func refresh() {
        guard let composer, composer.textView.isFirstResponder, composer.textView.markedTextRange == nil,
              let caret, let menu = source.menu(text: composer.text, cursor: caret) else {
            askedForToken = false
            return show(nil)
        }
        if menu.loading, !askedForToken {
            askedForToken = true
            loading = Task { [weak self, source] in
                try? await source.load()
                self?.loading = nil
                self?.refresh()
            }
        }
        show(menu.rows.isEmpty && !(menu.loading && loading != nil) ? nil : menu)
    }

    private func show(_ menu: SlashMenuView?) {
        if menu == nil, card == nil { return }
        guard let card = card ?? install() else { return }
        if let menu { card.show(rows: menu.rows, loading: menu.loading) }
        let visible = menu != nil
        guard card.isHidden == visible else { return }
        card.isHidden = false
        card.alpha = visible ? 0 : 1
        card.transform = visible ? CGAffineTransform(translationX: 0, y: 8) : .identity
        UIView.animate(withDuration: 0.22, delay: 0, options: [.curveEaseOut, .beginFromCurrentState, .allowUserInteraction]) {
            card.alpha = visible ? 1 : 0
            card.transform = visible ? .identity : CGAffineTransform(translationX: 0, y: 8)
        } completion: { _ in
            if card.alpha == 0 { card.isHidden = true }
        }
    }

    /// Floats above the composer in the screen's root view, like the `@`
    /// suggestions (inside the bottom stack it would push the transcript).
    private func install() -> SlashMenuCard? {
        guard let root = controller?.view, let composer, composer.isDescendant(of: root) else { return nil }
        let card = SlashMenuCard()
        card.isHidden = true
        card.translatesAutoresizingMaskIntoConstraints = false
        card.onPick = { [weak self] name in self?.pick(name) }
        root.addSubview(card)
        NSLayoutConstraint.activate([
            card.leadingAnchor.constraint(equalTo: composer.leadingAnchor),
            card.trailingAnchor.constraint(equalTo: composer.trailingAnchor),
            card.bottomAnchor.constraint(equalTo: composer.topAnchor, constant: -8),
        ])
        self.card = card
        return card
    }

    private func pick(_ name: String) {
        guard let composer, let caret,
              let edit = source.accept(text: composer.text, cursor: caret, name: name) else { return show(nil) }
        UISelectionFeedbackGenerator().selectionChanged()
        composer.text = edit.text
        composer.textView.selectedRange = NSRange(location: Int(edit.cursor), length: 0)
        askedForToken = false
        show(nil)
    }
}

/// Glass list of the agent's commands above the composer: `/name` in mono,
/// the description after it. A phone has no arrow keys, so rows are tapped
/// and the query narrows the list.
final class SlashMenuCard: UIView {
    var onPick: ((String) -> Void)?
    private let card = Glass.surface(radius: 18)
    private let scroll = UIScrollView()
    private let stack = UIStackView()
    private let loadingRow = SlashMenuCard.makeLoadingRow()
    private var scrollHeight: NSLayoutConstraint!
    private static let rowHeight: CGFloat = 44
    private static let maxHeight: CGFloat = 208

    private(set) var names: [String] = []
    var isLoadingShown: Bool { !loadingRow.isHidden }

    override init(frame: CGRect) {
        super.init(frame: frame)
        card.translatesAutoresizingMaskIntoConstraints = false
        addSubview(card)
        stack.axis = .vertical
        stack.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)
        scroll.alwaysBounceVertical = false
        scroll.showsVerticalScrollIndicator = false
        let column = UIStackView(arrangedSubviews: [scroll, loadingRow])
        column.axis = .vertical
        column.translatesAutoresizingMaskIntoConstraints = false
        card.contentView.addSubview(column)
        scrollHeight = scroll.heightAnchor.constraint(equalToConstant: 0)
        NSLayoutConstraint.activate([
            card.topAnchor.constraint(equalTo: topAnchor),
            card.leadingAnchor.constraint(equalTo: leadingAnchor),
            card.trailingAnchor.constraint(equalTo: trailingAnchor),
            card.bottomAnchor.constraint(equalTo: bottomAnchor),
            column.topAnchor.constraint(equalTo: card.contentView.topAnchor, constant: 4),
            column.leadingAnchor.constraint(equalTo: card.contentView.leadingAnchor),
            column.trailingAnchor.constraint(equalTo: card.contentView.trailingAnchor),
            column.bottomAnchor.constraint(equalTo: card.contentView.bottomAnchor, constant: -4),
            stack.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            stack.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: scroll.frameLayoutGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: scroll.frameLayoutGuide.trailingAnchor),
            scrollHeight,
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Rows under the loading line: agents answer in seconds when cold.
    func show(rows: [SlashCommandRow], loading: Bool) {
        let names = rows.map(\.name)
        if names != self.names || stack.arrangedSubviews.count != rows.count {
            self.names = names
            stack.arrangedSubviews.forEach { $0.removeFromSuperview() }
            for (i, row) in rows.enumerated() { stack.addArrangedSubview(button(row, index: i)) }
            scroll.contentOffset = .zero
        }
        scrollHeight.constant = min(Self.maxHeight, CGFloat(rows.count) * Self.rowHeight)
        loadingRow.isHidden = !loading
    }

    private func button(_ row: SlashCommandRow, index: Int) -> UIButton {
        var c = UIButton.Configuration.plain()
        c.contentInsets = NSDirectionalEdgeInsets(top: 0, leading: 14, bottom: 0, trailing: 14)
        c.titleLineBreakMode = .byTruncatingTail
        let text = NSMutableAttributedString(string: "/\(row.name)", attributes: [
            .font: Fonts.ui(.monoMedium, 13.5), .foregroundColor: Palette.text,
        ])
        if !row.subtitle.isEmpty {
            text.append(NSAttributedString(string: "   \(row.subtitle)", attributes: [
                .font: Fonts.ui(.sans, 12.5), .foregroundColor: Palette.tertiary,
            ]))
        }
        c.attributedTitle = AttributedString(text)
        let name = row.name
        let b = UIButton(configuration: c, primaryAction: UIAction { [weak self] _ in self?.onPick?(name) })
        b.contentHorizontalAlignment = .leading
        b.titleLabel?.numberOfLines = 1
        b.accessibilityIdentifier = "slash-\(index)"
        b.accessibilityLabel = "/\(row.name)"
        b.accessibilityHint = row.subtitle
        b.heightAnchor.constraint(equalToConstant: Self.rowHeight).isActive = true
        return b
    }

    private static func makeLoadingRow() -> UIView {
        let spinner = UIActivityIndicatorView(style: .medium)
        spinner.color = Palette.tertiary
        spinner.startAnimating()
        let label = UILabel()
        label.text = "Asking the agent what it offers…"
        label.font = Fonts.ui(.sans, 13)
        label.textColor = Palette.tertiary
        let row = UIStackView(arrangedSubviews: [spinner, label, UIView()])
        row.axis = .horizontal
        row.spacing = 10
        row.isLayoutMarginsRelativeArrangement = true
        row.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 0, leading: 14, bottom: 0, trailing: 14)
        row.heightAnchor.constraint(equalToConstant: rowHeight).isActive = true
        return row
    }
}
