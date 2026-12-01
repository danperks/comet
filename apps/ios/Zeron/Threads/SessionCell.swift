import UIKit

/// What a session row shows. Built from the core's front-page snapshot.
struct SessionRowVM: Hashable {
    enum Status: Hashable {
        case idle
        case completed
        case working
        case awaiting
        case errored
        /// Activity's: woken from sleep and not looked at since. Set only
        /// while Activity is on (`ActivityList.decorate`).
        case woke
    }

    enum PR: Hashable {
        case open, draft, merged, closed
    }

    let id: String
    var title: String
    var projectName: String
    /// False for project-less sessions (the tile reads "H" for Home, like desktop).
    var hasProject: Bool
    var colorIndex: Int
    var harness: String?
    var branch: String?
    var pr: PR?
    var prNumber: UInt64?
    var machineName: String? = nil
    var status: Status
    var timeLabel: String
    var unseen: Bool
    var pinned: Bool
    var sendFailed: Bool
    /// The project's space, for its icon (`SpaceIconStore`).
    var projectId: String? = nil
    /// The engine it runs on: where its agent's sleep lives.
    var deviceId: String? = nil
    /// 1 when this row is drawn under its parent. Grandchildren are not listed.
    var depth: Int = 0
    /// The last side chat under its parent: the tree guide ends in an elbow.
    var lastSibling = false
    var look: SessionRowLook = .current
    /// Waiting on background work that will wake its agent (drawn as
    /// Working: `status` reads `.working`).
    var waiting = false
    /// …on a process its agent said it waits on: Stop Waiting is offered.
    var canStopWaiting = false
    /// The first thing it waits on, for its second line ("Codex · Build
    /// box · Audit the parser"), and how many more ("+1 more" at its end).
    var waitingOn: String?
    var waitingMore = 0
    /// Asleep until then (Activity's Asleep).
    var sleepUntil: Date?
    /// Woke from sleep then, and not seen since.
    var wokeAt: Date?
    /// Its last move (the recency sort key).
    var lastActivity = Date(timeIntervalSince1970: 0)
    /// Its agent put itself to sleep and its host holds the wake
    /// (`SleepDirectory`; not Activity's `sleepUntil`, which is the user's).
    var agentSleep: AgentSleep.Row?
}

/// Folder row ("Pinned 2 ›", "P0 3 ›").
struct FolderRowVM: Hashable {
    let id: String
    var name: String
    var count: Int
    var symbol: String
}

/// Two-line session row, laid out by hand: fixed height, no Auto Layout
/// solving per cell, no text measurement beyond single-line labels. Status
/// and PR badge follow the desktop sidebar.
///
///   [mark]  Title of the session ··········· ⠿ Working
///           [P] project  branch ············· ⎇ 412
final class SessionCell: UICollectionViewListCell {
    static var height: CGFloat { (62 * TypeScale.factor).rounded() }
    /// One line: Compact in the session-list choices.
    static var compactHeight: CGFloat { (44 * TypeScale.factor).rounded() }
    /// A side chat: its title alone, behind the tree guide.
    static var sideChatHeight: CGFloat { (36 * TypeScale.factor).rounded() }

    private let harness = UIImageView()
    private let title = FadingLabel()
    private let meta = FadingLabel()
    private let time = UILabel()
    private let status = StatusGlyph()
    private let prBadge = PRBadgeView()
    private let more = UILabel()
    private let guide = CAShapeLayer()
    private var vm: SessionRowVM?
    /// The session open beside the sidebar (iPad): a quiet fill.
    var isCurrent = false { didSet { if isCurrent != oldValue { setNeedsUpdateConfiguration() } } }

    override init(frame: CGRect) {
        super.init(frame: frame)
        title.textColor = Palette.text
        time.textAlignment = .right
        harness.contentMode = .scaleAspectFit
        harness.tintColor = Palette.text
        more.textAlignment = .right
        for v in [harness, title, meta, time, status, prBadge, more] as [UIView] { contentView.addSubview(v) }
        guide.fillColor = nil
        guide.lineWidth = 1.5
        guide.lineCap = .round
        guide.actions = ["path": NSNull(), "position": NSNull(), "bounds": NSNull(), "hidden": NSNull()]
        contentView.layer.addSublayer(guide)
        var bg = UIBackgroundConfiguration.listCell()
        bg.backgroundColor = .clear
        backgroundConfiguration = bg
        // The project tile is a rasterized attachment: redraw it in the new tone.
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (cell: SessionCell, _) in
            if let vm = cell.vm { cell.configure(vm) }
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override func updateConfiguration(using state: UICellConfigurationState) {
        var bg = UIBackgroundConfiguration.listCell().updated(for: state)
        bg.backgroundColor = state.isHighlighted || state.isSelected ? Palette.controlFill : isCurrent ? Palette.rowActive : .clear
        bg.cornerRadius = 16
        bg.backgroundInsets = NSDirectionalEdgeInsets(top: 1, leading: 8, bottom: 1, trailing: 8)
        backgroundConfiguration = bg
    }

    /// Fixed height: skip Auto Layout self-sizing entirely.
    override func preferredLayoutAttributesFitting(_ attrs: UICollectionViewLayoutAttributes) -> UICollectionViewLayoutAttributes {
        attrs.size.height = vm.map { $0.depth > 0 ? Self.sideChatHeight : $0.look.compact ? Self.compactHeight : Self.height } ?? Self.height
        return attrs
    }

    /// Desktop precedence: a failed send beats everything; then the live
    /// state; then an active agent sleep (even if the last reply is unseen —
    /// the bold title still marks unreadness); then unseen-and-finished reads
    /// "Done"; otherwise the time.
    static func corner(_ vm: SessionRowVM) -> (word: String, color: UIColor, glyph: StatusGlyph.Kind)? {
        if let state = liveCorner(vm) { return state }
        if let sleep = vm.agentSleep {
            return (sleep.corner, Palette.secondary, .symbol("moon", Palette.secondary))
        }
        if vm.status == .completed && vm.unseen {
            return ("Done", StatusTone.done, .check(StatusTone.done))
        }
        return nil
    }

    private static func liveCorner(_ vm: SessionRowVM) -> (word: String, color: UIColor, glyph: StatusGlyph.Kind)? {
        if vm.sendFailed { return ("Failed", Palette.danger, .dot(Palette.danger)) }
        switch vm.status {
        case .working: return ("Working", StatusTone.working, .spinner)
        case .awaiting: return ("Input", StatusTone.input, .dot(StatusTone.input))
        case .errored: return ("Failed", StatusTone.failed, .dot(StatusTone.failed))
        case .woke: return ("Woke", StatusTone.input, .symbol("alarm", StatusTone.input))
        case .completed, .idle: return nil
        }
    }

    func configure(_ vm: SessionRowVM) {
        self.vm = vm
        let look = vm.look
        if vm.depth > 0 {
            configureSideChat(vm)
            return
        }
        guide.isHidden = true
        time.isHidden = false
        harness.isHidden = !look.showHarness
        meta.isHidden = look.compact
        harness.image = BrandMarks.image(for: vm.harness ?? "claude-code", side: Self.markSide)
        title.text = vm.title
        title.font = Fonts.ui(vm.unseen ? .sansSemibold : .sansMedium, 16.5)
        title.textColor = vm.unseen || vm.status != .idle ? Palette.text : Palette.text.withAlphaComponent(0.88)
        // The project tile rides the meta line as an attachment, so it starts
        // at the title's leading edge. It sits inside the line box: centering
        // it on the x-height hung the bottom curve past the descender, and
        // the line clipped that flat.
        let metaFont = Fonts.ui(.sans, TypeScale.size(13.5))
        let tileSide = ProjectTile.lineSide(wanted: (14 * TypeScale.factor).rounded(), font: metaFont)
        let icon = vm.projectId.flatMap { SpaceIconStore.shared.image(spaceId: $0) }
        let tile = NSTextAttachment(image: icon.map { ProjectTile.image(icon: $0, side: tileSide) }
            ?? ProjectTile.image(name: vm.hasProject ? vm.projectName : "Home", colorIndex: vm.colorIndex, side: tileSide))
        tile.bounds = ProjectTile.lineBounds(side: tileSide, font: metaFont)
        let metaText = look.showProjectIcon ? NSMutableAttributedString(attachment: tile) : NSMutableAttributedString()
        if let waitingOn = vm.waitingOn {
            // Waiting on its subagents: what on, in place of project · branch.
            metaText.append(NSAttributedString(string: (metaText.length > 0 ? "  " : "") + "Waiting on " + waitingOn, attributes: [.font: metaFont, .foregroundColor: Palette.secondary]))
        } else {
            var place = look.showProjectLabel ? [vm.projectName] : []
            if look.showMachineLabel, let machine = vm.machineName, !machine.isEmpty, machine != vm.projectName { place.append(machine) }
            if !place.isEmpty {
                metaText.append(NSAttributedString(string: (metaText.length > 0 ? "  " : "") + place.joined(separator: " · "), attributes: [.font: metaFont, .foregroundColor: Palette.secondary]))
            }
        }
        if vm.waitingOn == nil, look.showBranch, let b = vm.branch, !b.isEmpty, let icon = BranchIcon.image?.withTintColor(Palette.subline, renderingMode: .alwaysOriginal) {
            // Desktop line 3: git-branch icon + branch in the subline tone.
            let font = Fonts.ui(.sans, 12.5)
            let side = (12 * TypeScale.factor).rounded()
            let attach = NSTextAttachment(image: icon)
            attach.bounds = CGRect(x: 0, y: (font.capHeight - side) / 2, width: side, height: side)
            if metaText.length > 0 { metaText.append(NSAttributedString(string: "   ")) }
            metaText.append(NSAttributedString(attachment: attach))
            metaText.append(NSAttributedString(string: " " + b, attributes: [.font: font, .foregroundColor: Palette.subline]))
        }
        meta.attributedText = metaText
        if look.showPullRequest, let pr = vm.pr, let n = vm.prNumber {
            prBadge.isHidden = false
            prBadge.configure(number: n, state: pr, size: TypeScale.size(11))
        } else {
            prBadge.isHidden = true
        }
        // "+1 more" where the PR badge would be (a long first line fades
        // before it otherwise).
        more.isHidden = vm.waitingOn == nil || vm.waitingMore == 0 || !prBadge.isHidden
        more.text = "+\(vm.waitingMore) more"
        more.font = Fonts.ui(.sansMedium, TypeScale.size(12.5))
        more.textColor = StatusTone.time
        let corner = Self.corner(vm)
        // The corner is its agent's sleep (nothing livelier to say).
        let asleep = Self.liveCorner(vm) == nil ? vm.agentSleep : nil
        if let corner, look.statusDot {
            // Status dot: the glyph beside the time, without the word. Asleep,
            // the time beside the moon is when it wakes, not when it last moved.
            time.text = asleep?.brief ?? (look.showActivity ? vm.timeLabel : nil)
            time.textColor = StatusTone.time
            time.font = Fonts.ui(.sansMedium, 13)
            status.kind = corner.glyph
            status.isHidden = false
        } else if let corner {
            time.text = corner.word
            time.textColor = corner.color
            time.font = Fonts.ui(.sansMedium, 13)
            status.kind = corner.glyph
            status.isHidden = false
        } else {
            time.text = look.showActivity ? vm.timeLabel : nil
            time.textColor = StatusTone.time
            time.font = Fonts.ui(.sansMedium, 13)
            status.kind = .none
            status.isHidden = true
        }
        // VoiceOver hears the sleep in full ("Sleeping · wakes in 2 hours").
        let spoken = asleep?.label ?? corner?.word
        var label = [vm.title, vm.projectName, spoken, prBadge.isHidden ? nil : prBadge.accessibilityLabel]
        if vm.depth > 0 { label.append("Side chat") }
        accessibilityLabel = label.compactMap { $0 }.joined(separator: ", ")
        accessibilityIdentifier = "session-\(vm.id)"
        setNeedsLayout()
    }

    /// One line under the parent: no harness, place, status, time or PR.
    private func configureSideChat(_ vm: SessionRowVM) {
        for v in [harness, meta, time, status, prBadge] as [UIView] { v.isHidden = true }
        guide.isHidden = false
        guide.strokeColor = Palette.tertiary.withAlphaComponent(0.5).resolvedColor(with: traitCollection).cgColor
        title.text = vm.title
        title.font = Fonts.ui(vm.unseen ? .sansSemibold : .sans, 15)
        title.textColor = vm.unseen ? Palette.text : Palette.secondary
        accessibilityLabel = [vm.title, "Side chat"].joined(separator: ", ")
        accessibilityIdentifier = "session-\(vm.id)"
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let b = contentView.bounds
        let look = vm?.look ?? SessionRowLook()
        let k = TypeScale.factor
        let left: CGFloat = 20
        if let vm, vm.depth > 0 {
            // Trunk under the parent's harness mark; the last child turns it
            // into a rounded elbow, the others carry it on to the next row.
            let trunk = left + Self.markSide / 2
            let midY = (b.height / 2).rounded()
            let elbowEnd = trunk + 12
            let radius: CGFloat = 6
            let path = UIBezierPath()
            path.move(to: CGPoint(x: trunk, y: 0))
            path.addLine(to: CGPoint(x: trunk, y: midY - radius))
            path.addQuadCurve(to: CGPoint(x: trunk + radius, y: midY), controlPoint: CGPoint(x: trunk, y: midY))
            path.addLine(to: CGPoint(x: elbowEnd, y: midY))
            if !vm.lastSibling {
                path.move(to: CGPoint(x: trunk, y: midY - radius))
                path.addLine(to: CGPoint(x: trunk, y: b.height))
            }
            guide.frame = b
            guide.path = path.cgPath
            let textX = left + Self.markSide + 14
            let titleH = (20 * k).rounded()
            title.frame = CGRect(x: textX, y: ((b.height - titleH) / 2).rounded(), width: max(0, b.width - 20 - textX), height: titleH)
            return
        }
        let right: CGFloat = 20
        let titleH = (22 * k).rounded()
        let metaH = (18 * k).rounded()
        // Title first: title over the location line; otherwise the reverse.
        // Compact: the title line alone, centred.
        let titleY = look.compact ? ((Self.compactHeight - titleH) / 2).rounded() : look.titleFirst ? (10 * k).rounded() : (31 * k).rounded()
        let metaY = look.titleFirst ? (35 * k).rounded() : (10 * k).rounded()
        // The mark centers on the title's x-height (font metrics, not the
        // line box): titles are mostly lowercase, and centering on the
        // capitals left the mark riding high — the project tile's rule too.
        let mark = Self.markSide
        let titleFont = title.font ?? Fonts.ui(.sansMedium, 16.5)
        let baseline = titleY + (titleH - titleFont.lineHeight) / 2 + titleFont.ascender
        harness.frame = CGRect(x: left, y: (baseline - titleFont.xHeight / 2 - mark / 2).rounded(), width: mark, height: mark)
        let textX = look.showHarness ? left + mark + 14 : left
        let tw = ceil(time.sizeThatFits(CGSize(width: 140, height: 40)).width)
        time.frame = CGRect(x: b.width - right - tw, y: titleY, width: tw, height: titleH)
        var trailing = tw > 0 ? time.frame.minX - 10 : b.width - right
        // The status glyph sits before the corner's word or time; nothing is
        // reserved before the title.
        if !status.isHidden {
            let x = tw > 0 ? time.frame.minX - 5 - 12 : b.width - right - 12
            status.frame = CGRect(x: x, y: titleY + titleH / 2 - 6, width: 12, height: 12)
            trailing = status.frame.minX - 10
        }
        if look.compact, !prBadge.isHidden {
            let size = prBadge.intrinsicContentSize
            prBadge.frame = CGRect(x: trailing - size.width, y: titleY + (titleH - size.height) / 2, width: size.width, height: size.height)
            trailing = prBadge.frame.minX - 10
        }
        title.frame = CGRect(x: textX, y: titleY, width: max(0, trailing - textX), height: titleH)
        guard !look.compact else { return }
        let x = textX
        var metaRight = b.width - right
        if !prBadge.isHidden {
            let size = prBadge.intrinsicContentSize
            prBadge.frame = CGRect(x: b.width - right - size.width, y: metaY + (metaH - size.height) / 2, width: size.width, height: size.height)
            metaRight = prBadge.frame.minX - 10
        } else if !more.isHidden {
            let w = ceil(more.sizeThatFits(CGSize(width: 120, height: metaH)).width)
            more.frame = CGRect(x: b.width - right - w, y: metaY, width: w, height: metaH)
            metaRight = more.frame.minX - 10
        }
        meta.frame = CGRect(x: x, y: metaY, width: max(0, metaRight - x), height: metaH)
    }

    /// Harness mark side.
    static let markSide: CGFloat = 20
}

/// Folder row: icon, name, count, chevron.
final class FolderCell: UICollectionViewListCell {
    static var height: CGFloat { (46 * TypeScale.factor).rounded() }

    override func preferredLayoutAttributesFitting(_ attrs: UICollectionViewLayoutAttributes) -> UICollectionViewLayoutAttributes {
        attrs.size.height = Self.height
        return attrs
    }

    func configure(_ vm: FolderRowVM) {
        var c = UIListContentConfiguration.cell()
        c.image = UIImage(systemName: vm.symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 16, weight: .regular))
        c.imageProperties.tintColor = Palette.secondary
        c.imageToTextPadding = 18
        let text = NSMutableAttributedString(string: vm.name, attributes: [.font: Fonts.ui(.sansMedium, 17), .foregroundColor: Palette.secondary])
        text.append(NSAttributedString(string: "  \(vm.count)", attributes: [.font: Fonts.ui(.sans, 17), .foregroundColor: Palette.tertiary]))
        c.attributedText = text
        c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 0, leading: 20, bottom: 0, trailing: 20)
        contentConfiguration = c
        var bg = UIBackgroundConfiguration.listCell()
        bg.backgroundColor = .clear
        backgroundConfiguration = bg
        accessories = [.disclosureIndicator(options: .init(tintColor: Palette.tertiary))]
        accessibilityIdentifier = "folder-\(vm.id)"
    }

    override func updateConfiguration(using state: UICellConfigurationState) {
        var bg = UIBackgroundConfiguration.listCell().updated(for: state)
        bg.backgroundColor = state.isHighlighted || state.isSelected ? Palette.controlFill : .clear
        bg.cornerRadius = 16
        bg.backgroundInsets = NSDirectionalEdgeInsets(top: 1, leading: 8, bottom: 1, trailing: 8)
        backgroundConfiguration = bg
    }
}

/// Foldable section header (desktop sidebar style): name, count, a live
/// glyph when something inside is working, and a disclosure chevron.
final class SectionHeaderCell: UICollectionViewListCell {
    struct State: Equatable {
        let id: String
        var title: String
        var count: Int
        var collapsed: Bool
        var live: StatusGlyph.Kind?
    }

    static var height: CGFloat { (40 * TypeScale.factor).rounded() }
    private let title = FadingLabel()
    private let count = UILabel()
    private let chevron = UIImageView(image: UIImage(systemName: "chevron.down", withConfiguration: UIImage.SymbolConfiguration(pointSize: 11, weight: .semibold)))
    private let live = StatusGlyph()
    private var shownCollapsed: Bool?

    override init(frame: CGRect) {
        super.init(frame: frame)
        title.textColor = Palette.secondary
        count.textColor = Palette.tertiary
        chevron.tintColor = Palette.tertiary
        chevron.contentMode = .center
        for v in [title, count, chevron, live] as [UIView] { contentView.addSubview(v) }
        accessibilityTraits = .button
    }

    required init?(coder: NSCoder) { fatalError() }

    override func preferredLayoutAttributesFitting(_ attrs: UICollectionViewLayoutAttributes) -> UICollectionViewLayoutAttributes {
        attrs.size.height = Self.height
        return attrs
    }

    override func updateConfiguration(using state: UICellConfigurationState) {
        var bg = UIBackgroundConfiguration.listCell().updated(for: state)
        bg.backgroundColor = state.isHighlighted ? Palette.controlFill : .clear
        bg.cornerRadius = 12
        bg.backgroundInsets = NSDirectionalEdgeInsets(top: 2, leading: 8, bottom: 2, trailing: 8)
        backgroundConfiguration = bg
    }

    func configure(_ s: State) {
        title.font = Fonts.ui(.sansSemibold, 13.5)
        count.font = Fonts.ui(.sansMedium, 13.5)
        title.text = s.title
        count.text = "\(s.count)"
        live.isHidden = s.live == nil
        if let kind = s.live { live.kind = kind }
        let rotate = { self.chevron.transform = s.collapsed ? CGAffineTransform(rotationAngle: -.pi / 2) : .identity }
        if shownCollapsed != nil, shownCollapsed != s.collapsed, window != nil {
            UIView.animate(withDuration: 0.3, delay: 0, usingSpringWithDamping: 0.85, initialSpringVelocity: 0, animations: rotate)
        } else {
            rotate()
        }
        shownCollapsed = s.collapsed
        accessibilityIdentifier = "section-\(s.id)"
        accessibilityLabel = "\(s.title), \(s.count)"
        accessibilityValue = s.collapsed ? "Collapsed" : "Expanded"
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let b = contentView.bounds
        let h: CGFloat = 20
        let y = b.height - h - 6
        let tw = ceil(title.sizeThatFits(b.size).width)
        title.frame = CGRect(x: 20, y: y, width: min(tw, b.width - 120), height: h)
        let cw = ceil(count.sizeThatFits(b.size).width)
        count.frame = CGRect(x: title.frame.maxX + 7, y: y, width: cw, height: h)
        live.frame = CGRect(x: count.frame.maxX + 7, y: y + h / 2 - 6, width: 12, height: 12)
        chevron.frame = CGRect(x: b.width - 20 - 16, y: y, width: 16, height: h)
    }
}
