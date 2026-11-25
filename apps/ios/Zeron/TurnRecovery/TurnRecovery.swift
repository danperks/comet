// The phone's half of Zeron's turn recovery. The core decides
// (`CoreClient.turnRecovery`, crates/client/src/turn_recovery.rs over the
// shared zeron_doc::turn_outcome predicate); this paints it:
//
// - a send whose turn ended without showing anything comes back into an empty
//   box, with "No reply came back, so your message is in the box again.";
// - a turn stopped part-way through shows "Stopped. Continue", which sends
//   the resume prompt on the same chat.
//
// The core notices sends itself (the composer's last submitted message), so
// the composer needs no hook: this follows the session, the box's text and
// the grace-period deadline the core asks to be woken for.

import UIKit

@MainActor
final class TurnRecoveryPresenter {
    private weak var composer: ComposerBar?
    private let tracker: TurnRecoveryTracker
    private var tokens: [AnyObject] = []
    private var textObserver: NSObjectProtocol?
    private var recheck: Timer?
    private var line: TurnRecoveryLine?

    static func attach(_ controller: UIViewController, chatId: String, app: AppModel, composer: ComposerBar) {
        guard let tracker = app.client?.turnRecovery(chatId: chatId) else { return }
        ZeronSessionHooks.keep(TurnRecoveryPresenter(chatId: chatId, app: app, composer: composer, tracker: tracker),
                               aliveWith: controller)
    }

    private init(chatId: String, app: AppModel, composer: ComposerBar, tracker: TurnRecoveryTracker) {
        self.composer = composer
        self.tracker = tracker
        tokens.append(app.observeSession(chatId) { [weak self] in self?.refresh() })
        // The chat row (live status, activity) rides workspace refreshes.
        tokens.append(app.observe { [weak self] in self?.refresh() })
        textObserver = NotificationCenter.default.addObserver(forName: UITextView.textDidChangeNotification,
                                                              object: composer.textView, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.refresh() }
        }
    }

    deinit {
        if let textObserver { NotificationCenter.default.removeObserver(textObserver) }
        recheck?.invalidate()
    }

    private func refresh() {
        guard let composer else { return }
        let text = composer.text
        let view = tracker.poll(draft: text, boxEmpty: text.isEmpty && composer.images.isEmpty)
        if let draft = view.handBack, composer.text.isEmpty {
            composer.text = draft
        }
        recheck?.invalidate()
        recheck = view.recheckAfterMs.map { ms in
            Timer.scheduledTimer(withTimeInterval: Double(ms) / 1000 + 0.05, repeats: false) { [weak self] _ in
                MainActor.assumeIsolated { self?.refresh() }
            }
        }
        show(caption: view.caption, offerContinue: view.offerContinue)
    }

    private func continueTurn() {
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        do {
            try tracker.continueTurn()
        } catch {
            NSLog("continue failed: \(error)")
        }
        refresh()
    }

    private func show(caption: String?, offerContinue: Bool) {
        if caption == nil, line == nil { return }
        guard let line = line ?? install() else { return }
        line.set(caption: caption, offerContinue: offerContinue)
        let hidden = caption == nil
        guard line.isHidden != hidden else { return }
        let stack = line.superview
        UIView.animate(withDuration: 0.25, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction]) {
            line.isHidden = hidden
            line.alpha = hidden ? 0 : 1
            stack?.layoutIfNeeded()
            stack?.superview?.layoutIfNeeded()
        }
    }

    /// Right above the composer, inside the session's bottom stack.
    private func install() -> TurnRecoveryLine? {
        guard let composer, let stack = composer.superview as? UIStackView,
              let index = stack.arrangedSubviews.firstIndex(of: composer) else { return nil }
        let line = TurnRecoveryLine()
        line.isHidden = true
        line.alpha = 0
        line.onContinue = { [weak self] in self?.continueTurn() }
        stack.insertArrangedSubview(line, at: index)
        self.line = line
        return line
    }
}

/// "No reply came back…" or "Stopped.  Continue", in small type.
final class TurnRecoveryLine: UIView {
    var onContinue: (() -> Void)?
    private let label = UILabel()
    private let resume = UIButton(type: .system)

    override init(frame: CGRect) {
        super.init(frame: frame)
        label.font = Fonts.ui(.sans, 13)
        label.textColor = Palette.tertiary
        label.lineBreakMode = .byTruncatingTail
        var config = UIButton.Configuration.plain()
        config.title = "Continue"
        config.baseForegroundColor = Palette.secondary
        config.contentInsets = NSDirectionalEdgeInsets(top: 2, leading: 4, bottom: 2, trailing: 4)
        config.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { attrs in
            var attrs = attrs
            attrs.font = Fonts.ui(.sansMedium, 13)
            return attrs
        }
        resume.configuration = config
        resume.accessibilityHint = "Asks the agent to pick up where it was stopped"
        resume.accessibilityIdentifier = "turn-recovery-continue"
        resume.addAction(UIAction { [weak self] _ in self?.onContinue?() }, for: .touchUpInside)
        resume.setContentHuggingPriority(.required, for: .horizontal)
        let row = UIStackView(arrangedSubviews: [label, resume, UIView()])
        row.axis = .horizontal
        row.alignment = .center
        row.spacing = 4
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.topAnchor.constraint(equalTo: topAnchor),
            row.bottomAnchor.constraint(equalTo: bottomAnchor),
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 14),
            row.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            heightAnchor.constraint(greaterThanOrEqualToConstant: 24),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    func set(caption: String?, offerContinue: Bool) {
        label.text = caption
        resume.isHidden = !offerContinue
    }

    var captionText: String? { label.text }
    var offersContinue: Bool { !resume.isHidden }
}
