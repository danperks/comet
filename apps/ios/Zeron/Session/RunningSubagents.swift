import UIKit

/// One child chat that is actively working, for the card under the latest
/// message of a top-level agent thread.
struct RunningSubagent: Equatable {
    var id: String
    /// `start_worker`'s `t-NN` tag, split off the title so titles fit.
    var taskTag: String?
    var title: String
    /// Live work (terminal report or latest reply); nil until the child has
    /// done something. Never its brief.
    var activity: String?
    var deviceName: String?
    var workingSinceMs: Int64
}

enum RunningSubagents {
    /// Children younger than this with nothing to show yet read "Starting…";
    /// older quiet ones get no subline.
    static let startingMs: Int64 = 60_000

    /// Working children only, most recently started first. Archived, idle,
    /// errored, awaiting, and completed stay off the card, and the whole card
    /// stays off while the parent (`parentIndicator`, an in-flight send
    /// reading Working) runs its own turn
    /// (`zeron_proto::view::shows_running_children`).
    static func select(_ children: [SessionRow], parentIndicator: ChatIndicator?, localDeviceId: String) -> [RunningSubagent] {
        guard parentIndicator != .working else { return [] }
        return children
            .filter { !$0.archived && $0.indicator == .working }
            .sorted { ($0.workingSinceMs ?? 0) > ($1.workingSinceMs ?? 0) }
            .map { row in
                let (tag, title) = splitTaskTag(row.title)
                let activity = row.activity?.trimmingCharacters(in: .whitespacesAndNewlines)
                return RunningSubagent(
                    id: row.id,
                    taskTag: tag,
                    title: title,
                    activity: activity?.isEmpty == false ? activity : nil,
                    deviceName: row.deviceId == localDeviceId ? nil : row.deviceName,
                    workingSinceMs: row.workingSinceMs ?? row.lastActivityMs
                )
            }
    }

    /// `"t-12: Fix the test"` → `("t-12", "Fix the test")`; anything else
    /// comes back whole (`zeron_proto::view::split_task_tag`).
    static func splitTaskTag(_ title: String) -> (tag: String?, title: String) {
        guard title.hasPrefix("t-") else { return (nil, title) }
        let digits = title.dropFirst(2).prefix { $0.isASCII && $0.isNumber }
        guard !digits.isEmpty else { return (nil, title) }
        let afterDigits = title.dropFirst(2 + digits.count)
        guard afterDigits.first == ":" else { return (nil, title) }
        let body = afterDigits.dropFirst().drop { $0 == " " || $0 == "\t" }
        guard !body.isEmpty else { return (nil, title) }
        return (String(title.prefix(2 + digits.count)), String(body))
    }

    /// The row's subline: the activity, "Starting…" while a quiet child is
    /// under a minute old, nothing for an older quiet one; the host device
    /// rides along when the child runs elsewhere.
    static func subline(_ agent: RunningSubagent, nowMs: Int64) -> String? {
        var line = agent.activity
        if line == nil, nowMs - agent.workingSinceMs < startingMs { line = "Starting…" }
        switch (line, agent.deviceName) {
        case let (line?, device?): return "\(line) · \(device)"
        case let (line?, nil): return line
        case let (nil, device?): return device
        case (nil, nil): return nil
        }
    }

    /// Coarse elapsed label. Callers tick this at most every 45s, and only
    /// while the card is on screen.
    static func elapsed(sinceMs: Int64, nowMs: Int64) -> String {
        let seconds = max(0, (nowMs - sinceMs) / 1000)
        if seconds < 60 { return "<1m" }
        let minutes = seconds / 60
        if minutes < 60 { return "\(minutes)m" }
        let hours = minutes / 60
        if hours < 48 { return "\(hours)h" }
        return "\(hours / 24)d"
    }
}

/// "N running" with one row per live child: a quiet rounded card in the
/// agent-card family (subtle fill, hairline border), laid out to the
/// transcript column by `TranscriptListView`.
final class RunningSubagentsCard: UIView {
    /// Every workspace revision sets this; only a real change rebuilds the
    /// rows (each carries an animated glyph).
    var agents: [RunningSubagent] = [] { didSet { if agents != oldValue { rebuild() } } }
    var nowMs: Int64 = 0 { didSet { refreshTimes() } }
    var onOpen: ((String) -> Void)?
    /// The card entered or left a window (the presenter's tick follows).
    var onWindowChange: (() -> Void)?

    static let radius: CGFloat = 12
    private static let padX: CGFloat = 6
    private static let rowPadX: CGFloat = 8

    private let title = UILabel()
    private let stack = UIStackView()
    private var rows: [Row] = []

    override init(frame: CGRect) {
        super.init(frame: frame)
        setContentHuggingPriority(.defaultLow, for: .horizontal)
        setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        backgroundColor = Palette.color(.agentCard)
        layer.cornerRadius = Self.radius
        layer.cornerCurve = .continuous
        layer.borderColor = Palette.color(.agentCardBorder).resolvedColor(with: traitCollection).cgColor
        title.font = Fonts.ui(.sansMedium, 12)
        title.textColor = Palette.secondary
        title.setContentHuggingPriority(.defaultLow, for: .horizontal)
        stack.axis = .vertical
        stack.spacing = 0
        let header = UIView()
        header.addSubview(title)
        title.translatesAutoresizingMaskIntoConstraints = false
        let column = UIStackView(arrangedSubviews: [header, stack])
        column.axis = .vertical
        column.spacing = 2
        column.translatesAutoresizingMaskIntoConstraints = false
        addSubview(column)
        NSLayoutConstraint.activate([
            title.topAnchor.constraint(equalTo: header.topAnchor),
            title.bottomAnchor.constraint(equalTo: header.bottomAnchor),
            title.leadingAnchor.constraint(equalTo: header.leadingAnchor, constant: Self.rowPadX),
            title.trailingAnchor.constraint(lessThanOrEqualTo: header.trailingAnchor, constant: -Self.rowPadX),
            column.topAnchor.constraint(equalTo: topAnchor, constant: 10),
            column.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
            column.leadingAnchor.constraint(equalTo: leadingAnchor, constant: Self.padX),
            column.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -Self.padX),
        ])
        accessibilityIdentifier = "running-subagents"
        registerForTraitChanges([UITraitUserInterfaceStyle.self, UITraitDisplayScale.self]) { (card: RunningSubagentsCard, _) in
            card.restyle()
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil { restyle() }
        onWindowChange?()
    }

    private func restyle() {
        layer.borderColor = Palette.color(.agentCardBorder).resolvedColor(with: traitCollection).cgColor
        layer.borderWidth = 1 / max(1, traitCollection.displayScale)
    }

    private func rebuild() {
        let n = agents.count
        title.text = n == 1 ? "1 running" : "\(n) running"
        for row in rows { row.removeFromSuperview() }
        rows = agents.map { agent in
            let row = Row()
            row.apply(agent, nowMs: nowMs)
            row.onTap = { [weak self] in self?.onOpen?(agent.id) }
            stack.addArrangedSubview(row)
            return row
        }
        isHidden = n == 0
    }

    private func refreshTimes() {
        for (row, agent) in zip(rows, agents) { row.apply(agent, nowMs: nowMs) }
    }

    /// One child: spinner, tag + title with the elapsed at the trailing
    /// edge, the live subline under it. Pressing washes the row.
    private final class Row: UIControl {
        var onTap: (() -> Void)?
        private let glyph = StatusGlyph()
        private let tagLabel = UILabel()
        private let title = UILabel()
        private let meta = UILabel()
        private let time = UILabel()

        override init(frame: CGRect) {
            super.init(frame: frame)
            layer.cornerRadius = 8
            layer.cornerCurve = .continuous
            glyph.kind = .spinner
            tagLabel.font = Fonts.ui(.sansMedium, 11.5)
            tagLabel.textColor = Palette.tertiary
            tagLabel.setContentHuggingPriority(.required, for: .horizontal)
            tagLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
            title.font = Fonts.ui(.sansMedium, 14.5)
            title.textColor = Palette.text
            title.lineBreakMode = .byTruncatingTail
            title.setContentHuggingPriority(.defaultLow, for: .horizontal)
            title.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            meta.font = Fonts.ui(.sans, 12.5)
            meta.textColor = Palette.tertiary
            meta.lineBreakMode = .byTruncatingTail
            meta.setContentHuggingPriority(.defaultLow, for: .horizontal)
            meta.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            time.font = Fonts.ui(.sans, 12)
            time.textColor = Palette.tertiary
            time.textAlignment = .right
            time.setContentHuggingPriority(.required, for: .horizontal)
            time.setContentCompressionResistancePriority(.required, for: .horizontal)
            let titleLine = UIStackView(arrangedSubviews: [tagLabel, title, time])
            titleLine.axis = .horizontal
            titleLine.alignment = .firstBaseline
            titleLine.spacing = 6
            titleLine.setCustomSpacing(10, after: title)
            let text = UIStackView(arrangedSubviews: [titleLine, meta])
            text.axis = .vertical
            text.spacing = 1
            let line = UIStackView(arrangedSubviews: [glyph, text])
            line.axis = .horizontal
            line.alignment = .center
            line.spacing = 8
            line.isUserInteractionEnabled = false
            line.translatesAutoresizingMaskIntoConstraints = false
            addSubview(line)
            NSLayoutConstraint.activate([
                line.topAnchor.constraint(equalTo: topAnchor, constant: 6),
                line.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
                line.leadingAnchor.constraint(equalTo: leadingAnchor, constant: RunningSubagentsCard.rowPadX),
                line.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -RunningSubagentsCard.rowPadX),
                glyph.widthAnchor.constraint(equalToConstant: 16),
                glyph.heightAnchor.constraint(equalToConstant: 16),
            ])
            addAction(UIAction { [weak self] _ in self?.onTap?() }, for: .touchUpInside)
            isAccessibilityElement = true
            accessibilityTraits = .button
        }

        required init?(coder: NSCoder) { fatalError() }

        override var isHighlighted: Bool {
            didSet {
                guard isHighlighted != oldValue else { return }
                let pressed = isHighlighted
                UIView.animate(withDuration: pressed ? 0.12 : 0.28, delay: 0, usingSpringWithDamping: pressed ? 1 : 0.7, initialSpringVelocity: 0, options: [.allowUserInteraction, .beginFromCurrentState]) {
                    self.backgroundColor = pressed ? Palette.controlFill : .clear
                }
            }
        }

        func apply(_ agent: RunningSubagent, nowMs: Int64) {
            tagLabel.text = agent.taskTag
            tagLabel.isHidden = agent.taskTag == nil
            title.text = agent.title
            let subline = RunningSubagents.subline(agent, nowMs: nowMs)
            meta.text = subline
            meta.isHidden = subline == nil
            time.text = RunningSubagents.elapsed(sinceMs: agent.workingSinceMs, nowMs: nowMs)
            accessibilityIdentifier = "running-subagent-\(agent.id)"
            accessibilityLabel = [agent.taskTag, agent.title].compactMap { $0 }.joined(separator: " ")
            accessibilityValue = subline
        }
    }
}

/// Pins the card as the transcript's trailing item. Hidden when nothing is
/// running or the parent itself is working. The elapsed tick is 45s and
/// only while the card is showing in a window and the app is foregrounded.
@MainActor
final class RunningSubagentsPresenter {
    private weak var list: TranscriptListView?
    private weak var app: AppModel?
    private let chatId: String
    private let card = RunningSubagentsCard()
    private var token: AnyObject?
    private lazy var timer = ForegroundTimer(interval: 45, tolerance: 10) { [weak self] in self?.tickElapsed() }
    private var onOpen: (String) -> Void

    static func attach(_ controller: SessionViewController, list: TranscriptListView, app: AppModel, onOpen: @escaping (String) -> Void) {
        guard app.row(controller.chatId)?.parentChatId == nil else { return }
        let presenter = RunningSubagentsPresenter(chatId: controller.chatId, list: list, app: app, onOpen: onOpen)
        ZeronSessionHooks.keep(presenter, aliveWith: controller)
    }

    private init(chatId: String, list: TranscriptListView, app: AppModel, onOpen: @escaping (String) -> Void) {
        self.chatId = chatId
        self.list = list
        self.app = app
        self.onOpen = onOpen
        card.onOpen = onOpen
        card.onWindowChange = { [weak self] in self?.armTimer() }
        list.trailingCard = card
        list.onColumnChange = { [weak self] in self?.refresh() }
        token = app.observe { [weak self] in self?.refresh() }
        refresh()
    }

    private func refresh() {
        guard let app, let list else { return }
        let selected = RunningSubagents.select(
            app.childRows(of: chatId),
            parentIndicator: app.row(chatId)?.indicator,
            localDeviceId: AppModel.deviceId
        )
        card.nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        card.agents = selected
        let show = !selected.isEmpty
        card.isHidden = !show
        if show {
            let column = list.columnRect
            let width = column.width > 0 ? column.width : 320
            let height = card.systemLayoutSizeFitting(
                CGSize(width: width, height: 0),
                withHorizontalFittingPriority: .required,
                verticalFittingPriority: .fittingSizeLevel
            ).height
            list.trailingHeight = height + TranscriptListView.trailingGap
        } else {
            list.trailingHeight = 0
        }
        armTimer()
    }

    /// Ticking only while there is something to age and a window to show
    /// it in; an off-screen or backgrounded card doesn't tick at all.
    private func armTimer() {
        if !card.agents.isEmpty, card.window != nil {
            timer.start()
        } else {
            timer.stop()
        }
    }

    private func tickElapsed() {
        guard let list, card.window != nil else { return }
        let frame = card.convert(card.bounds, to: list)
        guard frame.intersects(list.bounds) else { return }
        card.nowMs = Int64(Date().timeIntervalSince1970 * 1000)
    }
}
