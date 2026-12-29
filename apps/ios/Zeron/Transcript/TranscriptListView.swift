import UIKit

/// How transcripts show LaTeX math, local to this phone: rendered (in one of
/// the core's bundled math faces) or as its TeX source.
enum MathSettings {
    static let didChange = Notification.Name("ZeronMathSettingsChanged")

    /// Off shows `$…$` as an inline code chip and `$$…$$` as a code block.
    static var render: Bool {
        get { UserDefaults.standard.object(forKey: "mathRender") as? Bool ?? true }
        set {
            UserDefaults.standard.set(newValue, forKey: "mathRender")
            NotificationCenter.default.post(name: didChange, object: nil)
        }
    }

    /// Stored by `key`; anything unknown reads as Fira Math.
    static var face: MathFace {
        get {
            let stored = UserDefaults.standard.string(forKey: "mathFont")
            return allFaces.first { key($0) == stored } ?? .fira
        }
        set {
            UserDefaults.standard.set(key(newValue), forKey: "mathFont")
            NotificationCenter.default.post(name: didChange, object: nil)
        }
    }

    static let allFaces: [MathFace] = [.fira, .stixTwo, .computerModern, .libertinus, .pagella, .euler]

    private static func key(_ f: MathFace) -> String {
        switch f {
        case .fira: "fira"
        case .stixTwo: "stixTwo"
        case .computerModern: "computerModern"
        case .libertinus: "libertinus"
        case .pagella: "pagella"
        case .euler: "euler"
        }
    }

    /// Formula size as a percent of the text around it (the desktop's
    /// options; Rust clamps to 75–200).
    static var size: Int {
        get { UserDefaults.standard.object(forKey: "mathSize") as? Int ?? 100 }
        set {
            UserDefaults.standard.set(newValue, forKey: "mathSize")
            NotificationCenter.default.post(name: didChange, object: nil)
        }
    }

    static let allSizes = [90, 100, 110, 120, 135, 150]

    static func label(_ f: MathFace) -> String {
        switch f {
        case .fira: "Fira Math"
        case .stixTwo: "STIX Two"
        case .computerModern: "Computer Modern"
        case .libertinus: "Libertinus"
        case .pagella: "Palatino"
        case .euler: "Euler"
        }
    }

    static func detail(_ f: MathFace) -> String {
        switch f {
        case .fira: "A sans that sits beside the interface font."
        case .stixTwo: "A serif with the Times-like TeX look."
        case .computerModern: "The classic LaTeX look."
        case .libertinus: "A warm book serif."
        case .pagella: "TeX Gyre Pagella, a Palatino serif."
        case .euler: "Zapf's upright, hand-drawn math."
        }
    }

    static func apply(to engine: TranscriptView) {
        engine.setMath(enabled: render, face: face, sizePercent: UInt16(clamping: size))
    }
}

/// Virtualized transcript host. Rust owns geometry: each `LayoutFrame` gives
/// exact row offsets, so this view only (1) asks which rows intersect the
/// viewport, (2) positions reusable `RowView`s there, and (3) keeps the user's
/// place across frames (anchor or follow-the-tail).
final class TranscriptListView: UIScrollView, RowViewDelegate, UIScrollViewDelegate {
    let engine: TranscriptView
    let fonts = StyleFonts()
    private(set) var current: LayoutFrame?
    private var visible: [UInt64: RowView] = [:]
    private var pool: [RowView] = []
    private var cache: [ModelKey: RowModel] = [:]
    /// Agent visuals by id: one live view each, moved between reused rows so
    /// its painted state survives row reconfigures.
    private var visuals: [String: VisualView] = [:]
    private var memoryObserver: NSObjectProtocol?
    private var mathObserver: NSObjectProtocol?
    private var densityObserver: NSObjectProtocol?
    private var lifecycleObservers: [NSObjectProtocol] = []

    deinit {
        if let memoryObserver { NotificationCenter.default.removeObserver(memoryObserver) }
        if let mathObserver { NotificationCenter.default.removeObserver(mathObserver) }
        if let densityObserver { NotificationCenter.default.removeObserver(densityObserver) }
        lifecycleObservers.forEach(NotificationCenter.default.removeObserver)
    }
    private var cacheOrder: [ModelKey] = []
    private var knownKeys = Set<UInt64>()
    private var inflight = Set<ModelKey>()
    private let prefetchQueue = DispatchQueue(label: "sh.zeron.transcript.prefetch", qos: .userInitiated)

    /// Rows are realized this far beyond the viewport (and prefetched further).
    var overscan: CGFloat = 700

    /// Attachment upload progress: rings on pending thumbnails.
    var uploadProgress: Double? {
        didSet {
            guard uploadProgress != oldValue else { return }
            for v in visible.values { v.uploadProgress = uploadProgress }
        }
    }

    /// Following the tail: new content keeps the bottom in view.
    private(set) var following = true

    /// Extra height under the last laid-out row (the running-subagents card).
    var trailingHeight: CGFloat = 0 {
        didSet {
            guard trailingHeight != oldValue else { return }
            refreshRunway()
            setNeedsLayout()
        }
    }
    /// Placed at the end of the transcript content, on the message column.
    /// Nil hides it.
    weak var trailingCard: UIView? {
        didSet {
            oldValue?.removeFromSuperview()
            if let trailingCard { addSubview(trailingCard) }
        }
    }
    /// Space between the last row and the trailing card (desktop `SPACE_MD`).
    static let trailingGap: CGFloat = 12
    /// The column changed width (rotation, Dynamic Type): the trailing card's
    /// owner re-measures it.
    var onColumnChange: (() -> Void)?

    /// The message column rows lay their content on (Rust `column_width`:
    /// `MARGIN_X` each side, capped at `READING_WIDTH` and centered), in this
    /// view's coordinates. Anything placed beside the rows aligns to it.
    var columnRect: CGRect {
        let margin = 18 * textScale
        let width = min(max(layoutWidth - margin * 2, 40), 768 * textScale)
        let x = max((layoutWidth - width) / 2, margin).rounded(.down)
        return CGRect(x: x, y: 0, width: width, height: 0)
    }
    var onFollowChange: ((Bool) -> Void)?
    /// A row's button was tapped (`sign-in` on an error card).
    var onAction: ((String) -> Void)?
    /// A subagent card was tapped (doc id, title, still running).
    var onSubagent: ((String, String, Bool) -> Void)?
    /// An agent message's sender caption was tapped (the sending chat's id).
    var onOpenChat: ((String) -> Void)?
    /// A link to a file on the chat's host (a path, `file://`, `zeron-file:`).
    var onOpenFile: ((TranscriptFileLink) -> Void)?
    /// The chat's online non-cloud host `(id, name)` when proxied browsing is
    /// available for this transcript.
    var proxyHostProvider: (() -> (id: String, name: String)?)?
    /// Open a URL in the in-app proxied browser routed via `deviceId`.
    var onOpenProxiedURL: ((URL, String) -> Void)?
    /// Fork the chat from the completed assistant message with this entry id.
    /// Nil hides "Fork from Here" (read-only transcripts).
    var onForkFromHere: ((String) -> Void)?
    /// Whether the chat's host supports forking from a specific message.
    var canForkFromHere: (() -> Bool)?
    var onDistanceFromBottom: ((CGFloat) -> Void)?
    var imageLoader: ((String, UIImageView) -> Void)?
    /// An attachment's picture, for an image chip opened full size.
    var imageFetcher: ((String) async -> UIImage?)?

    // MARK: Runway (desktop transcript.rs `OwnTurnAnchor`)
    //
    // On an immediate send the prompt glides to the top of the viewport and
    // the content is held at least one viewport tall below it, so the reply
    // streams into reserved space without the view moving on every token.
    // The reply consumes the reservation; once it fills it, the runway retires
    // and the normal follow-the-tail spring takes over. A drag releases the
    // hold (the reservation stays as plain scroll room); coming back to the
    // bottom — or Jump to latest — glides back to the held position.
    private struct OwnTurn {
        /// The prompt row, once its (optimistic) echo is laid out.
        var key: UInt64?
        /// User rows that existed at send time (the new one is the prompt).
        var before: Set<UInt64>
    }
    private var ownTurn: OwnTurn?
    /// Content height the runway holds (nil: the frame's own height).
    private var runwayHeight: CGFloat?
    /// Desktop OWN_SEND_GLIDE_RETAIN: 15% of the remaining glide per 60 fps
    /// frame (~90% in ~230 ms), ease-out.
    private static let glideRetain: Double = 0.85

    /// User rows near the tail right now (a new one after this is ours).
    private func recentUserKeys() -> Set<UInt64> {
        var keys = Set<UInt64>()
        if let frame = current {
            let n = frame.rowCount()
            for i in stride(from: Int(n) - 1, through: max(0, Int(n) - 24), by: -1) {
                if let p = frame.placement(index: UInt32(i)), p.kind == .user { keys.insert(p.key) }
            }
        }
        return keys
    }

    /// Reserve the reply's space below the prompt about to be sent (every
    /// immediate send; queued sends keep the live turn's runway).
    func beginOwnTurn() {
        queuedTurn = nil
        ownTurn = OwnTurn(key: nil, before: recentUserKeys())
        setFollowing(true)
    }

    /// A message queued behind the live turn: it gets the runway once its
    /// bubble materializes in the transcript (desktop
    /// `promote_materialized_queued_turn`), not before — the live turn keeps
    /// its own until then.
    func expectQueuedTurn() {
        if queuedTurn == nil { queuedTurn = recentUserKeys() }
    }
    private var queuedTurn: Set<UInt64>?

    /// Resolve the prompt row and the height the runway holds for `frame`.
    private func contentHeight(for frame: LayoutFrame) -> CGFloat {
        let natural = CGFloat(frame.totalHeight()) + trailingHeight
        if let before = queuedTurn {
            let n = Int(frame.rowCount())
            for i in stride(from: n - 1, through: max(0, n - 12), by: -1) {
                if let p = frame.placement(index: UInt32(i)), p.kind == .user, !before.contains(p.key) {
                    // The queued prompt landed: promote it to own the runway.
                    queuedTurn = nil
                    ownTurn = OwnTurn(key: p.key, before: before)
                    setFollowing(true)
                    break
                }
            }
        }
        guard var turn = ownTurn else {
            runwayHeight = nil
            return natural
        }
        if turn.key == nil {
            let n = Int(frame.rowCount())
            for i in stride(from: n - 1, through: max(0, n - 12), by: -1) {
                if let p = frame.placement(index: UInt32(i)), p.kind == .user, !turn.before.contains(p.key) {
                    turn.key = p.key
                    break
                }
            }
            ownTurn = turn
        }
        guard let key = turn.key, let i = frame.indexOf(key: key), let p = frame.placement(index: i) else {
            // Echo not laid out yet: hold still (desktop returns early too).
            return max(natural, runwayHeight ?? 0)
        }
        // Hold offset puts the prompt row (its turn gap included) at the top of
        // the visible area; the reservation makes that the max offset.
        let hold = CGFloat(p.y) - adjustedContentInset.top
        let minimum = hold + bounds.height - adjustedContentInset.bottom
        if natural >= minimum - 0.5 {
            // Filled: the ordinary tail follow takes over. The anchor stays for
            // the turn, so if the viewport grows past the reply again (the
            // keyboard going away) the space is reserved again instead of the
            // prompt dropping back down.
            runwayHeight = nil
            return natural
        }
        runwayHeight = minimum
        return minimum
    }

    /// The composer's inset changes with the keyboard: resize the runway in
    /// the same pass, so "the bottom" stays the held position (otherwise the
    /// prompt dipped and glided back).
    override var contentInset: UIEdgeInsets {
        didSet { if contentInset != oldValue { refreshRunway() } }
    }

    /// Insets / viewport changed (keyboard, rotation): re-size the runway.
    private func refreshRunway() {
        guard ownTurn != nil, let frame = current else { return }
        let height = contentHeight(for: frame)
        if abs(contentSize.height - height) > 0.5 {
            contentSize = CGSize(width: layoutWidth, height: height)
            if following, !isTracking { startSpring() }
        }
    }

    /// A disclosure the user just toggled: its next height change tweens with
    /// the desktop fold (140 ms ease-out).
    private var pendingFold: UInt64?
    /// Row frames animate during this apply (fold / tool-row arrival).
    private var frameAnimation: UIViewPropertyAnimator?

    private var spring: CADisplayLink?
    private var lastSpringTick: CFTimeInterval = 0
    private var viewportWidth: CGFloat = 0
    private var textScale: CGFloat = 1

    private struct ModelKey: Hashable {
        let key: UInt64
        let version: UInt64
        let width: Float
    }

    init(engine: TranscriptView) {
        self.engine = engine
        super.init(frame: .zero)
        alwaysBounceVertical = true
        keyboardDismissMode = .interactive
        contentInsetAdjustmentBehavior = .always
        showsVerticalScrollIndicator = true
        backgroundColor = .clear
        let tap = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
        tap.cancelsTouchesInView = false
        addGestureRecognizer(tap)
        addInteraction(UIContextMenuInteraction(delegate: self))
        panGestureRecognizer.addTarget(self, action: #selector(panned(_:)))
        delegate = self
        // Display models are a pure cache (rebuilt from the frame on demand).
        memoryObserver = NotificationCenter.default.addObserver(forName: UIApplication.didReceiveMemoryWarningNotification, object: nil, queue: .main) { [weak self] _ in
            self?.cache.removeAll()
            self?.cacheOrder.removeAll()
            self?.pool.forEach { $0.removeFromSuperview() }
            self?.pool.removeAll()
        }
        // Rebuilt rows get new versions, so stale models just stop matching.
        MathSettings.apply(to: engine)
        mathObserver = NotificationCenter.default.addObserver(forName: MathSettings.didChange, object: nil, queue: .main) { [weak self] _ in
            guard let self else { return }
            MathSettings.apply(to: self.engine)
        }
        TranscriptDensitySettings.apply(to: engine)
        densityObserver = NotificationCenter.default.addObserver(forName: TranscriptDensitySettings.didChange, object: nil, queue: .main) { [weak self] _ in
            guard let self else { return }
            TranscriptDensitySettings.apply(to: self.engine)
        }
        let center = NotificationCenter.default
        lifecycleObservers = [
            center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
                Self.backgrounded = true
                guard let self, self.spring != nil else { return }
                self.stopSpring()
                if self.following, !self.isTracking { self.contentOffset.y = self.maxOffsetY }
            },
            center.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { _ in
                Self.backgrounded = false
            },
        ]
    }

    required init?(coder: NSCoder) { fatalError() }

    // MARK: Viewport

    /// The width between the side insets. They needn't match (landscape,
    /// the iPhone Duo's camera edge); the adjusted inset already shifts the
    /// content past the leading one, so rows span only what's left.
    private var layoutWidth: CGFloat {
        max(0, bounds.width - adjustedContentInset.left - adjustedContentInset.right)
    }

    override func adjustedContentInsetDidChange() {
        super.adjustedContentInsetDidChange()
        refreshRunway()
        // When safe-area or bottom insets settle after the first frame (e.g.
        // nav bar / home indicator landing mid-push), keep the tail pinned
        // instead of leaving an offset gap that later triggers a follow spring.
        if following, !isTracking, !isSpringRunning, current != nil, abs(contentOffset.y - maxOffsetY) > 0.5 {
            contentOffset.y = maxOffsetY
        }
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let scale = UIFontMetrics(forTextStyle: .body).scaledValue(for: 17) / 17
        var columnChanged = false
        if layoutWidth != viewportWidth || scale != textScale {
            viewportWidth = layoutWidth
            textScale = scale
            engine.setViewport(width: Float(layoutWidth), textScale: Float(scale))
            columnChanged = true
        }
        layoutRows()
        refreshRunway()
        if let trailingCard {
            let column = columnRect
            let y = max(0, contentSize.height - trailingHeight) + Self.trailingGap
            trailingCard.frame = CGRect(x: column.minX, y: y, width: column.width, height: max(0, trailingHeight - Self.trailingGap))
            trailingCard.isHidden = trailingHeight < 1
        }
        if columnChanged { onColumnChange?() }
        reportDistance()
    }

    var maxOffsetY: CGFloat {
        max(-adjustedContentInset.top, contentSize.height + adjustedContentInset.bottom - bounds.height)
    }

    var distanceFromBottom: CGFloat { maxOffsetY - contentOffset.y }

    private var lastReportedY: CGFloat = 0

    /// Follow re-engages only when the user *returns* to the tail: momentum
    /// carrying the list down into the last 70pt. Never while the finger is
    /// down — a drag that starts at the bottom would otherwise re-latch
    /// immediately and spring back down on release.
    private func reportDistance() {
        let distance = distanceFromBottom
        onDistanceFromBottom?(distance)
        let movingDown = contentOffset.y > lastReportedY + 0.1
        lastReportedY = contentOffset.y
        if !following, !isTracking, isDecelerating, movingDown || distance <= 0, distance < 70 {
            setFollowing(true)
        }
    }

    private func setFollowing(_ value: Bool) {
        guard following != value else { return }
        following = value
        onFollowChange?(value)
        if !value { stopSpring() }
    }

    /// A drag hands control to the user. Releasing within 70pt of the tail
    /// while not flinging away from it hands control back.
    @objc private func panned(_ pan: UIPanGestureRecognizer) {
        switch pan.state {
        case .began:
            setFollowing(false)
        case .ended, .cancelled:
            // Finger moving up (negative y) scrolls toward the tail.
            if distanceFromBottom < 70, pan.velocity(in: self).y <= 50 { setFollowing(true) }
        default:
            break
        }
    }

    /// Status-bar tap: the user is going to the top, not the tail.
    func scrollViewShouldScrollToTop(_ scrollView: UIScrollView) -> Bool {
        setFollowing(false)
        return true
    }

    /// Stop following the tail (programmatic scrolling, benchmarks).
    func releaseFollow() { setFollowing(false) }

    /// Jump (or glide) to the newest content and resume following.
    func scrollToBottom(animated: Bool) {
        setFollowing(true)
        if animated {
            startSpring(fast: true)
        } else {
            stopSpring()
            contentOffset.y = maxOffsetY
        }
    }

    /// The key of the first row laid out for transcript entry `entryId`
    /// (stable across frames, unlike its index).
    func rowKey(forEntry entryId: String) -> UInt64? {
        guard let frame = current, let i = frame.indexOfEntry(entryId: entryId) else { return nil }
        return frame.placement(index: i)?.key
    }

    /// The row's top edge (where its message starts) is inside the visible
    /// band — between the bar's edge effect and the composer.
    func rowTopIsInView(key: UInt64) -> Bool {
        guard let frame = current, let i = frame.indexOf(key: key), let p = frame.placement(index: i) else { return false }
        let top = contentOffset.y + adjustedContentInset.top
        let bottom = contentOffset.y + bounds.height - adjustedContentInset.bottom
        return CGFloat(p.y) >= top - 1 && CGFloat(p.y) < bottom
    }

    /// Put the row (its turn gap included) at the top of the visible area,
    /// leaving the tail. False when the row isn't in the current frame.
    @discardableResult
    func scrollToRow(key: UInt64, animated: Bool) -> Bool {
        guard let frame = current, let i = frame.indexOf(key: key), let p = frame.placement(index: i) else { return false }
        setFollowing(false)
        let target = min(maxOffsetY, max(-adjustedContentInset.top, CGFloat(p.y) - adjustedContentInset.top))
        setContentOffset(CGPoint(x: contentOffset.x, y: target), animated: animated && !UIAccessibility.isReduceMotionEnabled)
        return true
    }

    /// The system scroll-edge effect only engages after an on-screen scroll;
    /// the first frame positions us mid-transition, so settle once visible.
    func settleEdgeEffect() {
        guard current != nil else { return }
        if following { stopSpring() }
        let target = following ? maxOffsetY : contentOffset.y
        contentOffset.y = target - 1
        contentOffset.y = target
    }

    // MARK: Frames

    private struct ScrollAnchor {
        let primary: (key: UInt64, y: CGFloat)
        let fallback: (key: UInt64, y: CGFloat)?

        func shift(in frame: LayoutFrame) -> CGFloat? {
            if let i = frame.indexOf(key: primary.key), let p = frame.placement(index: i) {
                return CGFloat(p.y) - primary.y
            }
            if let fallback, let i = frame.indexOf(key: fallback.key), let p = frame.placement(index: i) {
                return CGFloat(p.y) - fallback.y
            }
            return nil
        }
    }

    private func visibleAnchor(in frame: LayoutFrame, offsetY: CGFloat) -> ScrollAnchor? {
        let visibleTop = offsetY + adjustedContentInset.top
        let visibleBottom = offsetY + bounds.height - adjustedContentInset.bottom
        guard let i = frame.indexAt(y: Float(max(0, visibleTop))),
              let first = frame.placement(index: i)
        else { return nil }
        // If the topmost row starts above the viewport and isn't an expanding
        // tool group or toggled disclosure, prefer the first row starting
        // inside the viewport so height changes in its scrolled-off top don't
        // shift the visible rows below it.
        if CGFloat(first.y) < visibleTop - 1,
           first.kind != .tools,
           first.key != pendingFold,
           let next = frame.placement(index: i + 1),
           CGFloat(next.y) < visibleBottom {
            return ScrollAnchor(
                primary: (next.key, CGFloat(next.y)),
                fallback: (first.key, CGFloat(first.y))
            )
        }
        return ScrollAnchor(primary: (first.key, CGFloat(first.y)), fallback: nil)
    }

    func apply(_ frame: LayoutFrame) {
        let state = Signposts.transcript.beginInterval("apply-frame")
        let t0 = CACurrentMediaTime()
        defer {
            Signposts.transcript.endInterval("apply-frame", state)
            TranscriptPerf.maxApplyMs = max(TranscriptPerf.maxApplyMs, (CACurrentMediaTime() - t0) * 1000)
        }
        if frame.styleCount() != fonts.count { fonts.update(frame.styles()) }
        let first = current == nil || current?.rowCount() == 0
        let oldOffsetY = contentOffset.y
        let anchor: ScrollAnchor? = if !first, let old = current {
            visibleAnchor(in: old, offsetY: oldOffsetY)
        } else {
            nil
        }
        let old = current
        current = frame
        if old == nil || old?.rowCount() == 0 {
            // Groups present when the transcript attaches never animate.
            ToolRailView.quietUntil = CACurrentMediaTime() + 0.8
        }
        let animation = rowAnimation(old: old, new: frame)
        let height = contentHeight(for: frame)
        if contentSize.height != height || contentSize.width != layoutWidth {
            contentSize = CGSize(width: layoutWidth, height: height)
        }
        if first {
            for i in 0..<frame.rowCount() { if let p = frame.placement(index: i) { knownKeys.insert(p.key) } }
            contentOffset.y = maxOffsetY
        } else if following {
            // A reflow for a new width (rotation, iPhone Duo folding) lands
            // on the tail at once; the follow spring visibly glided there
            // under the system's fold animation.
            if let old, old.width() != frame.width() {
                stopSpring()
                contentOffset.y = maxOffsetY
            } else {
                if !isVisibleOnScreen {
                    for i in 0..<frame.rowCount() { if let p = frame.placement(index: i) { knownKeys.insert(p.key) } }
                }
                // Compensate synchronously for off-screen layout shifts above
                // the viewport (PR marks, visuals, synced history) so visible
                // rows stay pixel-locked instead of jumping and bouncing back.
                if let shift = anchor?.shift(in: frame), abs(shift) > 0.5 {
                    let minY = -adjustedContentInset.top
                    contentOffset.y = min(maxOffsetY, max(minY, oldOffsetY + shift))
                }
                if !isTracking {
                    startSpring()
                }
            }
        } else if let shift = anchor?.shift(in: frame) {
            let minY = -adjustedContentInset.top
            let lower = (isTracking || isDecelerating) ? min(minY, oldOffsetY) : minY
            let upper = (isTracking || isDecelerating) ? max(maxOffsetY, oldOffsetY) : maxOffsetY
            let target = min(upper, max(lower, oldOffsetY + shift))
            if abs(target - contentOffset.y) > 0.5 {
                // Shift bounds (not contentOffset) so momentum survives.
                bounds.origin.y = target
            }
        }
        let offsetShift = contentOffset.y - oldOffsetY
        layoutRows(animation: animation, offsetShift: offsetShift)
    }

    /// Fold toggles tween 140 ms ease-out; a visible tool group that grew
    /// (a new call arrived) reveals over 360 ms expo — desktop timings.
    private func rowAnimation(old: LayoutFrame?, new: LayoutFrame) -> UIViewPropertyAnimator? {
        guard let old, isVisibleOnScreen, !UIAccessibility.isReduceMotionEnabled else { return nil }
        func height(_ f: LayoutFrame, _ key: UInt64) -> Float? {
            f.indexOf(key: key).flatMap { f.placement(index: $0)?.height }
        }
        if let key = pendingFold, let a = height(old, key), let b = height(new, key), a != b {
            pendingFold = nil
            return UIViewPropertyAnimator(duration: Motion.fold, curve: .easeOut)
        }
        let visibleTop = contentOffset.y + adjustedContentInset.top
        let visibleBottom = contentOffset.y + bounds.height - adjustedContentInset.bottom
        let grew = visible.contains { key, view in
            view.kind == .tools
                && view.frame.maxY > visibleTop
                && view.frame.minY < visibleBottom
                && (height(new, key) ?? 0) > (height(old, key) ?? .greatestFiniteMagnitude)
        }
        return grew ? UIViewPropertyAnimator(duration: Motion.rowReveal, timingParameters: Motion.expo) : nil
    }

    private func layoutRows(animation: UIViewPropertyAnimator? = nil, offsetShift: CGFloat = 0) {
        guard let frame = current else { return }
        var moves: [(RowView, CGRect)] = []
        let state = Signposts.transcript.beginInterval("layout-rows")
        let t0 = CACurrentMediaTime()
        defer {
            Signposts.transcript.endInterval("layout-rows", state)
            TranscriptPerf.maxLayoutMs = max(TranscriptPerf.maxLayoutMs, (CACurrentMediaTime() - t0) * 1000)
        }
        let y0 = contentOffset.y - overscan
        let y1 = contentOffset.y + bounds.height + overscan
        let placements = frame.rowsIn(y0: Float(y0), y1: Float(y1))
        var seen = Set<UInt64>(minimumCapacity: placements.count)
        let width = frame.width()
        for p in placements {
            seen.insert(p.key)
            let view: RowView
            if let v = visible[p.key] {
                view = v
            } else {
                view = pool.popLast() ?? { TranscriptPerf.viewsCreated += 1; return RowView() }()
                view.delegate = self
                visible[p.key] = view
                if view.superview !== self { addSubview(view) }
                view.isHidden = false
            }
            let stale = view.model == nil || view.version != p.version || view.model?.display.width != width || view.key != p.key
            if stale, view.key == p.key, view.model?.display.width == width,
               cache[ModelKey(key: p.key, version: p.version, width: width)] == nil {
                // Same row, new content (a streaming tail): keep painting the
                // current model and build the new one off the main thread.
                upgradeAsync(p, frame: frame)
            } else if stale {
                view.configure(model(for: p, frame: frame), kind: p.kind)
                view.uploadProgress = uploadProgress
                if !knownKeys.contains(p.key) {
                    knownKeys.insert(p.key)
                    view.alpha = 0
                    UIView.animate(withDuration: 0.28, delay: 0, options: [.curveEaseOut, .allowUserInteraction]) { view.alpha = 1 }
                }
            }
            let rect = CGRect(x: 0, y: CGFloat(p.y), width: layoutWidth, height: CGFloat(p.height))
            if animation != nil, abs(offsetShift) > 0.5, !view.frame.isEmpty, !stale || view.key == p.key {
                // Keep existing rows at their pre-shift screen position before
                // deciding whether any screen-space frame change animates.
                view.frame.origin.y += offsetShift
            }
            if view.frame != rect {
                // Existing rows tween with the animation; new ones just land.
                if animation != nil, !view.frame.isEmpty, !stale || view.key == p.key {
                    moves.append((view, rect))
                } else {
                    view.frame = rect
                }
            }
        }
        for (key, view) in visible where !seen.contains(key) {
            visible[key] = nil
            view.isHidden = true
            view.layer.removeAllAnimations()
            view.alpha = 1
            pool.append(view)
        }
        if let animation, !moves.isEmpty {
            for (view, _) in moves where view.kind == .tools { view.clipsToBounds = true }
            animation.addAnimations { for (view, rect) in moves { view.frame = rect } }
            animation.addCompletion { _ in for (view, _) in moves { view.clipsToBounds = false } }
            animation.startAnimation()
        } else {
            for (view, rect) in moves { view.frame = rect }
        }
        prefetch(frame: frame, around: y0...y1)
    }

    private func model(for p: RowPlacement, frame: LayoutFrame) -> RowModel {
        let k = ModelKey(key: p.key, version: p.version, width: frame.width())
        if let m = cache[k] { return m }
        let state = Signposts.transcript.beginInterval("build-model-sync")
        let t0 = CACurrentMediaTime()
        TranscriptPerf.syncBuilds += 1
        defer {
            Signposts.transcript.endInterval("build-model-sync", state)
            TranscriptPerf.maxSyncBuildMs = max(TranscriptPerf.maxSyncBuildMs, (CACurrentMediaTime() - t0) * 1000)
        }
        let display = frame.display(index: p.index)!
        let m = RowModel(display: display, fonts: fonts)
        store(m, for: k)
        return m
    }

    private func store(_ m: RowModel, for k: ModelKey) {
        if cache[k] == nil { cacheOrder.append(k) }
        cache[k] = m
        if cacheOrder.count > 500 {
            for old in cacheOrder.prefix(100) { cache[old] = nil }
            cacheOrder.removeFirst(100)
        }
    }

    private func upgradeAsync(_ p: RowPlacement, frame: LayoutFrame) {
        let k = ModelKey(key: p.key, version: p.version, width: frame.width())
        guard !inflight.contains(k) else { return }
        inflight.insert(k)
        let fonts = self.fonts
        prefetchQueue.async { [weak self] in
            guard let d = frame.display(index: p.index) else { return }
            let model = RowModel(display: d, fonts: fonts)
            TranscriptPerf.asyncBuilds += 1
            DispatchQueue.main.async {
                guard let self else { return }
                self.inflight.remove(k)
                self.store(model, for: k)
                // Apply only if this is still the newest version on screen.
                if let view = self.visible[p.key], let current = self.current,
                   let i = current.indexOf(key: p.key), current.placement(index: i)?.version == p.version {
                    view.configure(model, kind: p.kind)
                    view.uploadProgress = self.uploadProgress
                }
            }
        }
    }

    /// Build display models for rows just beyond the realized band off-main,
    /// in the direction of travel first.
    private func prefetch(frame: LayoutFrame, around band: ClosedRange<CGFloat>) {
        let ahead = bounds.height * 1.5
        // Direction of travel only matters mid-gesture; spring ticks and
        // streaming frames (most layout passes) head for the tail.
        let down = !(isTracking || isDecelerating) || panGestureRecognizer.velocity(in: self).y <= 0
        let ranges = down
            ? [(band.upperBound, band.upperBound + ahead), (band.lowerBound - ahead / 2, band.lowerBound)]
            : [(band.lowerBound - ahead, band.lowerBound), (band.upperBound, band.upperBound + ahead / 2)]
        var todo: [RowPlacement] = []
        for (a, b) in ranges where b > 0 {
            for p in frame.rowsIn(y0: Float(a), y1: Float(b)) {
                let k = ModelKey(key: p.key, version: p.version, width: frame.width())
                if cache[k] == nil, !inflight.contains(k) {
                    inflight.insert(k)
                    todo.append(p)
                }
            }
        }
        guard !todo.isEmpty else { return }
        let fonts = self.fonts
        prefetchQueue.async { [weak self] in
            let built = todo.compactMap { p -> (ModelKey, RowModel)? in
                guard let d = frame.display(index: p.index) else { return nil }
                return (ModelKey(key: p.key, version: p.version, width: frame.width()), RowModel(display: d, fonts: fonts))
            }
            DispatchQueue.main.async {
                guard let self else { return }
                for (k, m) in built {
                    self.inflight.remove(k)
                    self.store(m, for: k)
                }
            }
        }
    }

    // MARK: Follow spring

    /// The display link is alive only while there is distance to close.
    var isSpringRunning: Bool { spring != nil }

    /// Glide to the tail. Nothing to do when the tail is already in place
    /// (a streaming frame that changed text but not height), or off screen /
    /// backgrounded, where it lands at once: a spring nobody sees still
    /// holds the panel at its top rate.
    ///
    /// The streaming follow runs at the panel's base rate: the critically
    /// damped approach is frame-rate independent (`dt` from the link), and
    /// 120 Hz for every token of a reply was the display's main cost. A
    /// user's own jump (`scrollToBottom(animated:)`) asks for the full
    /// ProMotion range for its short glide.
    /// Whether the list is actually visible to the user (on screen, not hidden
    /// behind the opening loader, not backgrounded).
    private var isVisibleOnScreen: Bool {
        window != nil && !isHidden && alpha > 0.01 && !Self.backgrounded
    }

    private func startSpring(fast: Bool = false) {
        let delta = maxOffsetY - contentOffset.y
        guard abs(delta) >= 0.5 else { return stopSpring() }
        guard isVisibleOnScreen else {
            stopSpring()
            contentOffset.y = maxOffsetY
            return
        }
        if let spring {
            if fast { spring.preferredFrameRateRange = Self.fastRange }
            return
        }
        let link = CADisplayLink(target: self, selector: #selector(springTick(_:)))
        link.preferredFrameRateRange = fast ? Self.fastRange : Self.followRange
        link.add(to: .main, forMode: .common)
        lastSpringTick = CACurrentMediaTime()
        spring = link
    }

    private static let followRange = CAFrameRateRange(minimum: 30, maximum: 60, preferred: 60)
    private static let fastRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)

    private func stopSpring() {
        spring?.invalidate()
        spring = nil
    }

    /// The app is in the background (PiP, a voice call, the delivery
    /// grace task keep the process running): springs land at once.
    private static var backgrounded = UIApplication.shared.applicationState == .background

    override func didMoveToWindow() {
        super.didMoveToWindow()
        // Under a pushed screen the frames keep coming; the tail lands
        // without a spring and glides again once back on screen.
        if window == nil, spring != nil {
            stopSpring()
            if following, !isTracking { contentOffset.y = maxOffsetY }
        }
    }

    @objc private func springTick(_ link: CADisplayLink) {
        let now = link.targetTimestamp
        let dt = min(1 / 30, max(0, now - lastSpringTick))
        lastSpringTick = now
        guard following, !isTracking else { return stopSpring() }
        let target = maxOffsetY
        let delta = target - contentOffset.y
        if abs(delta) < 0.5 {
            contentOffset.y = target
            return stopSpring()
        }
        if runwayHeight != nil {
            // Runway glide: the desktop's frame-rate-independent ease-out.
            let frames = min(8, dt / (1.0 / 60))
            contentOffset.y += delta * CGFloat(1 - pow(Self.glideRetain, frames))
        } else {
            // Critically damped approach: feels like the tail "settles" into place.
            contentOffset.y += delta * CGFloat(1 - exp(-dt * 16))
        }
    }

    /// The first user message bubble currently laid out (handoff target).
    func firstUserBubble(in target: UIView) -> CGRect? {
        let rows = visible.values.filter { $0.kind == .user && !$0.isHidden }.sorted { $0.frame.minY < $1.frame.minY }
        for row in rows {
            guard let d = row.model?.display,
                  let box = d.boxes.first(where: { $0.color == .userBubble && $0.scroller == nil })
            else { continue }
            let r = CGRect(x: CGFloat(box.x), y: CGFloat(box.y), width: CGFloat(box.w), height: CGFloat(box.h))
            return row.convert(r, to: target)
        }
        return nil
    }

    // MARK: Interaction

    @objc private func tapped(_ tap: UITapGestureRecognizer) {
        let point = tap.location(in: self)
        guard let row = visible.values.first(where: { !$0.isHidden && $0.frame.contains(point) }),
              let target = row.linkTarget(at: tap.location(in: row))
        else { return }
        if let onOpenFile, let file = TranscriptFileLink(target) {
            onOpenFile(file)
            return
        }
        guard let url = URL(string: target) else { return }
        rowView(row, open: url)
    }

    func rowView(_ view: RowView, toggle key: UInt64) {
        UISelectionFeedbackGenerator().selectionChanged()
        pendingFold = key
        engine.toggle(key: key)
    }

    func rowView(_ view: RowView, toggleDetail detail: UInt64, open: Bool) {
        pendingFold = view.key
        engine.toggleDetail(row: view.key, detail: detail, open: open)
    }

    func rowView(_ view: RowView, perform action: String) {
        onAction?(action)
    }

    func rowView(_ view: RowView, openSubagent docId: String, title: String, running: Bool) {
        onSubagent?(docId, title, running)
    }

    func rowView(_ view: RowView, open url: URL) {
        guard let vc = findViewController() else { return }
        // An image chip opens its upload full size, as its thumbnail did.
        // An agent's `[title](zeron-chat:<id>)`, or a conversation deep link,
        // opens that chat here. Routing through the system would leave the app.
        if let id = ZeronDeepLink.inAppChatId(url), let target = ZeronDeepLink.url(chatId: id) {
            DeepLinkRouter.shared.open(target)
            return
        }
        if url.scheme == "zeron-preview" {
            guard let reference = URLComponents(url: url, resolvingAgainstBaseURL: false)?
                .queryItems?.first(where: { $0.name == "ref" })?.value
            else { return }
            Task { @MainActor [weak self, weak view, weak vc] in
                guard let image = await self?.imageFetcher?(reference), let view, let vc else { return }
                vc.present(ImageViewer(image: image, source: view), animated: true)
            }
            return
        }
        // A sender caption opens the chat that sent the message.
        if url.scheme == "zeron-chat" {
            guard let id = URLComponents(url: url, resolvingAgainstBaseURL: false)?
                .queryItems?.first(where: { $0.name == "id" })?.value
            else { return }
            onOpenChat?(id)
            return
        }
        // Loopback, mDNS, and Tailscale links route through the chat's online host.
        if ProxiedBrowserURL.shouldProxyByDefault(url),
           let host = proxyHostProvider?(),
           let onOpenProxiedURL {
            onOpenProxiedURL(url, host.id)
            return
        }
        SlackPermalink.open(url, from: vc)
    }

    func rowView(_ view: RowView, imageFor reference: String, into imageView: UIImageView) {
        imageLoader?(reference, imageView)
    }

    func rowView(_ view: RowView, visualFor id: String) -> UIView? {
        if let live = visuals[id] { return live }
        guard let session = engine.visual(id: id) else { return nil }
        let live = VisualView(session: session, scale: traitCollection.displayScale)
        live.openURL = { [weak self, weak live] url in
            guard let self, let row = live?.superview as? RowView else { return }
            self.rowView(row, open: url)
        }
        visuals[id] = live
        return live
    }

    fileprivate func row(at point: CGPoint) -> RowView? {
        visible.values.first { !$0.isHidden && $0.frame.contains(point) }
    }
}

extension TranscriptListView: UIContextMenuInteractionDelegate {
    func contextMenuInteraction(_ interaction: UIContextMenuInteraction, configurationForMenuAtLocation location: CGPoint) -> UIContextMenuConfiguration? {
        guard let row = row(at: location), let model = row.model, let frame = current,
              let index = frame.indexOf(key: model.display.key)
        else { return nil }
        let block = model.display.copyText
        let rowPoint = convert(location, to: row)
        let tappedLinkURL: URL? = row.linkTarget(at: rowPoint).flatMap(URL.init(string:)).flatMap {
            ProxiedBrowserURL.isHTTP($0) ? $0 : nil
        }
        let proxyHost = tappedLinkURL != nil ? proxyHostProvider?() : nil
        let forkState: RowForkState? = (onForkFromHere != nil && canForkFromHere?() != false) ? frame.forkState(index: index) : nil
        return UIContextMenuConfiguration(identifier: NSNumber(value: model.display.key), previewProvider: nil) { [weak self] _ in
            var actions: [UIMenuElement] = []
            if let url = tappedLinkURL, let host = proxyHost, let openProxied = self?.onOpenProxiedURL {
                actions.append(UIAction(title: "Open via \(host.name)", image: UIImage(systemName: "globe")) { _ in
                    openProxied(url, host.id)
                })
            }
            if !block.isEmpty {
                actions.append(UIAction(title: "Copy", image: UIImage(systemName: "doc.on.doc")) { _ in
                    UIPasteboard.general.string = block
                })
            }
            if let message = frame.messageText(index: index), !message.isEmpty, message != block {
                actions.append(UIAction(title: "Copy Message", image: UIImage(systemName: "doc.on.clipboard")) { _ in
                    UIPasteboard.general.string = message
                })
            }
            let selectable = frame.messageText(index: index) ?? block
            if !selectable.isEmpty {
                actions.append(UIAction(title: "Select Text", image: UIImage(systemName: "character.cursor.ibeam")) { [weak self] _ in
                    self?.presentSelection(selectable)
                })
            }
            if let forkAction = Self.forkMenuAction(for: forkState, onFork: { [weak self] entryId in
                self?.onForkFromHere?(entryId)
            }) {
                actions.append(UIMenu(options: .displayInline, children: [forkAction]))
            }
            return actions.isEmpty ? nil : UIMenu(children: actions)
        }
    }

    static func forkMenuAction(for state: RowForkState?, onFork: ((String) -> Void)?) -> UIAction? {
        guard let state, let onFork else { return nil }
        switch state {
        case let .available(entryId):
            return UIAction(title: "Fork from Here", image: UIImage(systemName: "arrow.triangle.branch")) { _ in
                onFork(entryId)
            }
        case .streaming:
            return UIAction(
                title: "Fork from Here",
                subtitle: "Once the reply has finished",
                image: UIImage(systemName: "arrow.triangle.branch"),
                attributes: .disabled
            ) { _ in }
        }
    }

    func contextMenuInteraction(_ interaction: UIContextMenuInteraction, previewForHighlightingMenuWithConfiguration configuration: UIContextMenuConfiguration) -> UITargetedPreview? {
        guard let key = (configuration.identifier as? NSNumber)?.uint64Value, let row = visible[key] else { return nil }
        let params = UIPreviewParameters()
        params.backgroundColor = Palette.background
        params.visiblePath = UIBezierPath(roundedRect: row.bounds.insetBy(dx: 8, dy: 0), cornerRadius: 16)
        return UITargetedPreview(view: row, parameters: params)
    }

    private func presentSelection(_ text: String) {
        guard let vc = findViewController() else { return }
        let sheet = SelectTextViewController(text: text)
        vc.present(UINavigationController(rootViewController: sheet), animated: true)
    }
}

extension UIView {
    func findViewController() -> UIViewController? {
        var r: UIResponder? = self
        while let next = r?.next {
            if let vc = next as? UIViewController { return vc }
            r = next
        }
        return nil
    }
}

/// Full-text selection for a message (the transcript itself is paint-only).
final class SelectTextViewController: UIViewController {
    private let text: String
    private let mono: Bool

    init(text: String, title: String = "Select Text", mono: Bool = false) {
        self.text = text
        self.mono = mono
        super.init(nibName: nil, bundle: nil)
        self.title = title
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        let tv = UITextView()
        tv.text = text
        tv.isEditable = false
        tv.font = mono ? Fonts.exact(.mono, UIFontMetrics(forTextStyle: .body).scaledValue(for: 14)) : Fonts.exact(.sans, UIFontMetrics(forTextStyle: .body).scaledValue(for: 16.5))
        tv.textColor = Palette.text
        tv.backgroundColor = .clear
        tv.textContainerInset = UIEdgeInsets(top: 16, left: 14, bottom: 32, right: 14)
        tv.frame = view.bounds
        tv.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(tv)
        navigationItem.rightBarButtonItem = UIBarButtonItem(systemItem: .done, primaryAction: UIAction { [weak self] _ in
            self?.dismiss(animated: true)
        })
        if !mono { DispatchQueue.main.async { tv.selectAll(nil) } }
    }
}
