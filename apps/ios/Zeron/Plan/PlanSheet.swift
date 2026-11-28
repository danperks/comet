// The agent's plan on the phone — the desktop's Plan tab (crates/ui/src/
// plan.rs) without a side pane. The core reads the plan out of the transcript
// (`CoreClient.planTracker`, crates/client/src/plan.rs); this paints it:
//
// - a written plan gets a pill in the composer's pill row (ComposerPills),
//   "· Ready to build" while it awaits Build; a bare checklist is the todos
//   pill's alone;
// - that pill (or "Plan" in the ⋯ menu) opens a sheet with the write-up, then
//   the checklist behind a rule with the step in flight marked;
// - while a written plan awaits Build and no turn runs, the sheet offers
//   Build: the core drops an explicit plan-mode pick from the chat's Mode and
//   sends the build prompt as an ordinary send (turn recovery watches it).

import UIKit

@MainActor
enum PlanPresenter {
    /// "Plan" in the session's ⋯ menu while the transcript holds one.
    static func menuItems(_ controller: UIViewController, chatId: String, app: AppModel) -> [UIMenuElement] {
        guard let tracker = app.client?.planTracker(chatId: chatId), let view = tracker.view() else { return [] }
        return [UIAction(title: view.title, image: UIImage(systemName: "checklist")) { [weak controller, weak app] _ in
            guard let controller, let app else { return }
            PlanViewController.present(from: controller, tracker: tracker, chatId: chatId, app: app)
        }]
    }
}

/// The plan as a page: the write-up, then its checklist behind a rule.
final class PlanViewController: UIViewController {
    private let tracker: PlanTracker
    private let chatId: String
    private weak var app: AppModel?
    private var token: AnyObject?
    private let titleLabel = UILabel()
    private let progressLabel = UILabel()
    private let buildButton = UIButton(type: .system)
    private let content = UIStackView()
    private var shown: PlanView?

    static func present(from controller: UIViewController, tracker: PlanTracker, chatId: String, app: AppModel) {
        var top = controller
        while let presented = top.presentedViewController { top = presented }
        top.present(PlanViewController(tracker: tracker, chatId: chatId, app: app), animated: true)
    }

    init(tracker: PlanTracker, chatId: String, app: AppModel) {
        self.tracker = tracker
        self.chatId = chatId
        self.app = app
        super.init(nibName: nil, bundle: nil)
        if let sheet = sheetPresentationController {
            sheet.detents = [.medium(), .large()]
            sheet.prefersGrabberVisible = true
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.elevated
        titleLabel.font = Fonts.ui(.sansSemibold, 17)
        titleLabel.textColor = Palette.text
        progressLabel.font = Fonts.ui(.sans, 13)
        progressLabel.textColor = Palette.secondary
        var build = UIButton.Configuration.filled()
        build.title = "Build"
        build.cornerStyle = .capsule
        build.baseBackgroundColor = Palette.text
        build.baseForegroundColor = Palette.background
        buildButton.configuration = build
        buildButton.accessibilityHint = "Leaves plan mode and asks the agent to implement the plan"
        buildButton.addAction(UIAction { [weak self] _ in self?.build() }, for: .touchUpInside)
        let close = Glass.circleButton(symbol: "xmark", size: 34, pointSize: 13, action: UIAction { [weak self] _ in
            self?.dismiss(animated: true)
        })
        close.accessibilityLabel = "Close"
        let header = UIStackView(arrangedSubviews: [titleLabel, progressLabel, UIView(), buildButton, close])
        header.axis = .horizontal
        header.alignment = .center
        header.spacing = 10
        header.setCustomSpacing(8, after: titleLabel)
        header.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(header)

        let rule = UIView()
        rule.backgroundColor = Palette.hairline
        rule.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(rule)

        let scroll = UIScrollView()
        scroll.alwaysBounceVertical = true
        scroll.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(scroll)
        content.axis = .vertical
        content.spacing = 16
        content.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(content)

        NSLayoutConstraint.activate([
            header.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 18),
            header.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 20),
            header.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -16),
            rule.topAnchor.constraint(equalTo: header.bottomAnchor, constant: 12),
            rule.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            rule.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            rule.heightAnchor.constraint(equalToConstant: 1),
            scroll.topAnchor.constraint(equalTo: rule.bottomAnchor),
            scroll.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            content.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor, constant: 20),
            content.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor, constant: -24),
            content.leadingAnchor.constraint(equalTo: scroll.frameLayoutGuide.leadingAnchor, constant: 20),
            content.trailingAnchor.constraint(equalTo: scroll.frameLayoutGuide.trailingAnchor, constant: -20),
        ])
        token = app?.observeSession(chatId) { [weak self] in self?.refresh() }
        refresh()
    }

    private func refresh() {
        let plan = tracker.view()
        guard plan != shown || content.arrangedSubviews.isEmpty else { return }
        shown = plan
        titleLabel.text = plan?.title ?? "Plan"
        progressLabel.text = plan?.progress
        progressLabel.isHidden = plan?.progress == nil
        buildButton.isHidden = !(plan?.canBuild ?? false)
        content.arrangedSubviews.forEach { $0.removeFromSuperview() }
        guard let plan else {
            let empty = UILabel()
            empty.text = "No plan yet. When the agent writes one it shows up here."
            empty.font = Fonts.ui(.sans, 14)
            empty.textColor = Palette.secondary
            empty.numberOfLines = 0
            empty.textAlignment = .center
            content.addArrangedSubview(empty)
            return
        }
        if let markdown = plan.markdown {
            let prose = UILabel()
            prose.numberOfLines = 0
            prose.attributedText = PlanProse.attributed(markdown)
            content.addArrangedSubview(prose)
        }
        if plan.markdown != nil, !plan.steps.isEmpty {
            let rule = UIView()
            rule.backgroundColor = Palette.hairline
            rule.heightAnchor.constraint(equalToConstant: 1).isActive = true
            content.addArrangedSubview(rule)
        }
        if !plan.steps.isEmpty {
            content.addArrangedSubview(PlanChecklist(steps: plan.steps))
        }
    }

    private func build() {
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        do {
            if try tracker.build() { dismiss(animated: true) }
        } catch {
            NSLog("plan build failed: \(error)")
        }
    }
}

/// The steps, done ones struck through, the step in flight marked.
final class PlanChecklist: UIStackView {
    init(steps: [PlanStepView]) {
        super.init(frame: .zero)
        axis = .vertical
        spacing = 12
        for step in steps {
            let glyph = UIImageView(image: UIImage(
                systemName: step.done ? "checkmark.circle.fill" : step.current ? "circle.dotted.circle" : "circle",
                withConfiguration: UIImage.SymbolConfiguration(pointSize: 14, weight: step.current ? .semibold : .regular)
            ))
            glyph.tintColor = step.current ? Palette.text : Palette.tertiary
            glyph.setContentHuggingPriority(.required, for: .horizontal)
            glyph.widthAnchor.constraint(equalToConstant: 18).isActive = true
            let label = UILabel()
            label.numberOfLines = 0
            var attrs: [NSAttributedString.Key: Any] = [
                .font: Fonts.ui(step.current ? .sansMedium : .sans, 15),
                .foregroundColor: step.done ? Palette.tertiary : step.current ? Palette.text : Palette.secondary,
            ]
            if step.done { attrs[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            label.attributedText = NSAttributedString(string: step.text, attributes: attrs)
            let row = UIStackView(arrangedSubviews: [glyph, label])
            row.axis = .horizontal
            row.alignment = .firstBaseline
            row.spacing = 10
            row.isAccessibilityElement = true
            row.accessibilityLabel = step.text
            row.accessibilityValue = step.done ? "Done" : step.current ? "In progress" : "To do"
            addArrangedSubview(row)
        }
    }

    required init(coder: NSCoder) { fatalError() }
}

/// A plan write-up as attributed text: ATX headings, bullets, fenced code and
/// inline emphasis / code / links. (The transcript's markdown lives in the
/// Rust layout; a sheet of one document doesn't need it.)
enum PlanProse {
    static func attributed(_ markdown: String) -> NSAttributedString {
        let out = NSMutableAttributedString()
        var inFence = false
        var first = true
        for raw in markdown.components(separatedBy: "\n") {
            let trimmed = raw.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("```") {
                inFence.toggle()
                continue
            }
            if !first { out.append(NSAttributedString(string: "\n")) }
            first = false
            if inFence {
                out.append(NSAttributedString(string: raw, attributes: [
                    .font: Fonts.ui(.mono, 13), .foregroundColor: Palette.secondary,
                ]))
                continue
            }
            var line = Substring(raw)
            var base = Fonts.ui(.sans, 15)
            let hashes = trimmed.prefix { $0 == "#" }.count
            if (1...6).contains(hashes), trimmed.dropFirst(hashes).first == " " {
                line = trimmed.dropFirst(hashes + 1)
                base = Fonts.ui(.sansSemibold, hashes == 1 ? 20 : hashes == 2 ? 17 : 15)
            } else if trimmed.hasPrefix("- ") || trimmed.hasPrefix("* ") {
                let indent = raw.prefix { $0 == " " }
                line = Substring(String(indent) + "•  " + trimmed.dropFirst(2))
            }
            out.append(inline(String(line), base: base))
        }
        return out
    }

    private static func inline(_ text: String, base: UIFont) -> NSAttributedString {
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard let parsed = try? AttributedString(markdown: text, options: options) else {
            return NSAttributedString(string: text, attributes: [.font: base, .foregroundColor: Palette.text])
        }
        let out = NSMutableAttributedString()
        for run in parsed.runs {
            let intent = run.inlinePresentationIntent ?? []
            var font = base
            if intent.contains(.code) {
                font = Fonts.exact(.mono, base.pointSize - 1)
            } else if intent.contains(.stronglyEmphasized) {
                font = Fonts.exact(.sansSemibold, base.pointSize)
            } else if intent.contains(.emphasized) {
                font = Fonts.exact(.sansItalic, base.pointSize)
            }
            var attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: Palette.text]
            if let link = run.link {
                attrs[.link] = link
                attrs[.foregroundColor] = Palette.accent
            }
            out.append(NSAttributedString(string: String(parsed[run.range].characters), attributes: attrs))
        }
        return out
    }
}
