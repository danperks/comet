import SwiftUI
import UIKit

/// TinySrv-style remote desktop surface: fit-to-screen video, pinch zoom,
/// two-finger viewport pan, two-finger right click, three-finger host
/// scrolling, and double-tap-and-drag. One finger moves the pointer like a
/// trackpad, or in Touch mode taps and scrolls the picture directly.
struct RemoteScreenSurface: UIViewRepresentable {
    let renderer: H264VideoRenderer
    /// Owned by the share, not the surface: PiP keeps playing from it after
    /// the surface is gone.
    let videoView: SampleBufferView
    let input: ScreenInputController
    var videoSize: CGSize
    var cursor: CGPoint
    var cursorVisible: Bool
    /// Read here so a switch of mode reaches the view.
    var mode = ScreenInputMode.trackpad
    /// The picture is of a display the host made for this view, so it covers
    /// the view. A mirrored monitor is fitted inside it, as always.
    var ownDisplay = false
    /// A half-folded iPhone Duo: the picture keeps to the far half and the
    /// near half is a trackpad. Nil everywhere else.
    var fold: ScreenFoldPanes?
    /// The room a picture has here, in points, whenever it changes.
    var onViewportChange: (CGSize) -> Void = { _ in }

    func makeUIView(context: Context) -> RemoteScreenSurfaceView {
        let view = RemoteScreenSurfaceView(renderer: renderer, videoView: videoView, input: input)
        view.onViewportChange = onViewportChange
        view.ownDisplay = ownDisplay
        view.fold = fold
        view.update(videoSize: videoSize, cursor: cursor, cursorVisible: cursorVisible)
        return view
    }

    func updateUIView(_ view: RemoteScreenSurfaceView, context: Context) {
        view.renderer = renderer
        view.input = input
        view.onViewportChange = onViewportChange
        view.ownDisplay = ownDisplay
        view.fold = fold
        view.modeChanged()
        view.update(videoSize: videoSize, cursor: cursor, cursorVisible: cursorVisible)
    }

    static func dismantleUIView(_ view: RemoteScreenSurfaceView, coordinator: Void) {
        view.teardown()
    }
}

/// Finger travel that should start a relative pointer drag. Below this, the
/// gesture stays a click. Unit-tested so the tap/drag split cannot regress
/// into "any movement is a pan".
func pointerTravelStartsDrag(_ translation: CGSize, threshold: CGFloat) -> Bool {
    hypot(translation.width, translation.height) >= threshold
}

/// One-finger pan that does not begin until the finger has moved `dragThreshold`
/// points. Until then it stays Possible, so a tap recognizer waiting for it to
/// fail still receives a stationary tap. A plain `UIPanGestureRecognizer`
/// begins on the first pixel and swallows that tap.
final class ThresholdPanGestureRecognizer: UIPanGestureRecognizer {
    var dragThreshold: CGFloat = 8
    /// iOS 26 resets a recognizer to `.possible` inside `reset` the moment it
    /// fails, so a tap waiting on `require(toFail:)` never observes `.failed`.
    /// A lift that never armed is reported here instead, with where the
    /// finger came down.
    var onStationaryLift: ((CGPoint) -> Void)?
    private var origin: CGPoint?
    private var armed = false

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        if origin == nil, let touch = touches.first {
            origin = touch.location(in: view)
        }
        armed = false
        super.touchesBegan(touches, with: event)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let origin, let touch = touches.first else {
            super.touchesMoved(touches, with: event)
            return
        }
        let location = touch.location(in: view)
        let translation = CGSize(width: location.x - origin.x, height: location.y - origin.y)
        guard armed || pointerTravelStartsDrag(translation, threshold: dragThreshold) else {
            return
        }
        armed = true
        super.touchesMoved(touches, with: event)
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
        let click = armed ? nil : origin
        super.touchesEnded(touches, with: event)
        origin = nil
        armed = false
        if let click { onStationaryLift?(click) }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) {
        origin = nil
        armed = false
        super.touchesCancelled(touches, with: event)
    }

    override func reset() {
        super.reset()
        origin = nil
        armed = false
    }
}

final class RemoteScreenSurfaceView: UIView, UIScrollViewDelegate, UIGestureRecognizerDelegate {
    private static let minimumZoom: CGFloat = 1
    private static let maximumZoom: CGFloat = 4
    private static let pointerThreshold: CGFloat = 8

    var renderer: H264VideoRenderer {
        didSet { renderer.attach(videoView.displayLayer) }
    }
    var input: ScreenInputController
    var ownDisplay = false {
        didSet { if ownDisplay != oldValue { setNeedsLayout() } }
    }
    /// A half-folded iPhone Duo's two halves, in this view. The picture is
    /// laid out in `display`; a finger on `controls` works a trackpad in
    /// either mode, through the same gestures as the rest of the view.
    var fold: ScreenFoldPanes? {
        didSet { if fold != oldValue { setNeedsLayout() } }
    }
    var onViewportChange: ((CGSize) -> Void)?

    private let scrollView = UIScrollView()
    private let videoView: SampleBufferView
    private let pointerPan = ThresholdPanGestureRecognizer()
    private let rightClickTap = UITapGestureRecognizer()
    private let hostScrollPan = UIPanGestureRecognizer()
    private let dragHold = SecondTapHoldGestureRecognizer()
    private let cursorLayer = CAShapeLayer()
    private let pointerHaptic = UIImpactFeedbackGenerator(style: .light)
    private let rightClickHaptic = UIImpactFeedbackGenerator(style: .medium)
    private let acceleration = ScreenPointerAcceleration.standard

    private var videoSize = CGSize(width: 16, height: 9)
    private var fittedSize = CGSize.zero
    /// Where the picture is laid out: the whole view, or a fold's far half.
    private var viewport = CGRect.zero
    private var reportedViewport = CGSize.zero
    private var lastFinger: CGPoint?
    private var pointerDragging = false
    private var dragHolding = false
    /// The mode a gesture started in. The switch can be flipped under it.
    private var panMode = ScreenInputMode.trackpad
    private var dragMode = ScreenInputMode.trackpad
    /// Folded: the mode of the last gesture, which says whether the cursor is
    /// under a finger or being steered from the trackpad half.
    private var steeringMode = ScreenInputMode.trackpad
    /// Touch mode: the one-finger drag started on the picture and scrolls it.
    private var touchScrolling = false
    private var lastTouchScroll = CGPoint.zero
    /// The last click made by a tap: when, where on this view, and where on
    /// the picture.
    private var lastTap: (at: TimeInterval, location: CGPoint, point: CGPoint?)?
    private var lastHostScroll = CGPoint.zero
    private var cursor = CGPoint(x: 0.5, y: 0.5)
    private var cursorVisible = true
    private var followCursor = true
    private var followTarget: CGPoint?
    private var followDisplayLink: CADisplayLink?

    init(renderer: H264VideoRenderer, videoView: SampleBufferView, input: ScreenInputController) {
        self.renderer = renderer
        self.videoView = videoView
        self.input = input
        super.init(frame: .zero)
        setup()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not from a nib") }

    func update(videoSize: CGSize, cursor: CGPoint, cursorVisible: Bool) {
        if videoSize.width > 0, videoSize.height > 0, self.videoSize != videoSize {
            self.videoSize = videoSize
            setNeedsLayout()
        }
        self.cursor = CGPoint(
            x: min(max(cursor.x, 0), 1),
            y: min(max(cursor.y, 0), 1)
        )
        self.cursorVisible = cursorVisible
        updateCursor()
        revealCursorIfNeeded()
    }

    func teardown() {
        if dragHolding {
            input.setDragging(false)
            dragHolding = false
        }
        stopFollowAnimation()
    }

    /// The mode changed: say what the gestures do now.
    func modeChanged() {
        let hint = switch input.mode {
        case .trackpad:
            "Drag to move. Tap to click. Double-tap and drag to drag. "
                + "Two-finger tap to right-click. Pinch to zoom. "
                + "Two-finger drag pans a zoomed screen. Three-finger drag scrolls the Mac."
        case .touch:
            "Tap to click where you tap. Drag to scroll. Double-tap and drag to drag. "
                + "Two-finger tap to right-click. Pinch to zoom. "
                + "Two-finger drag pans a zoomed screen. Three-finger drag scrolls the Mac."
        }
        accessibilityHint = fold == nil || input.mode == .trackpad
            ? hint
            : hint + " The lower half of the screen is a trackpad."
    }

    /// What one finger means where it came down: the fold's near half is a
    /// trackpad whatever the mode.
    private func mode(at location: CGPoint) -> ScreenInputMode {
        fold?.controls.contains(location) == true ? .trackpad : input.mode
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        viewport = ScreenPictureLayout.viewport(in: bounds, fold: fold)
        scrollView.frame = viewport
        if window != nil, viewport.size != reportedViewport {
            reportedViewport = viewport.size
            onViewportChange?(viewport.size)
        }
        let next = ScreenPictureLayout.pictureSize(
            video: videoSize, in: viewport.size, madeForViewport: ownDisplay
        )
        // Covering the view takes the last fraction of a percent of stretch.
        // Otherwise the view is the picture's shape, and a frame of another
        // shape (the first after a resize) is fitted inside it.
        videoView.displayLayer.videoGravity =
            ownDisplay && next == viewport.size ? .resize : .resizeAspect
        if next != fittedSize {
            let zoom = scrollView.zoomScale.clamped(to: Self.minimumZoom...Self.maximumZoom)
            fittedSize = next
            scrollView.setZoomScale(Self.minimumZoom, animated: false)
            videoView.bounds = CGRect(origin: .zero, size: next)
            videoView.frame = CGRect(origin: .zero, size: next)
            scrollView.contentSize = next
            scrollView.setZoomScale(zoom, animated: false)
            renderer.attach(videoView.displayLayer)
        }
        updateInsets()
        updateViewportPan()
        updateCursor()
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        setNeedsLayout()
    }

    override func accessibilityActivate() -> Bool {
        input.tap()
        pointerHaptic.impactOccurred(intensity: 0.7)
        return true
    }

    override func accessibilityScroll(_ direction: UIAccessibilityScrollDirection) -> Bool {
        let delta: CGSize
        switch direction {
        case .up: delta = CGSize(width: 0, height: -120)
        case .down: delta = CGSize(width: 0, height: 120)
        case .left: delta = CGSize(width: -120, height: 0)
        case .right: delta = CGSize(width: 120, height: 0)
        default: return false
        }
        input.scroll(by: delta)
        return true
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? { videoView }

    func scrollViewDidZoom(_ scrollView: UIScrollView) {
        updateInsets()
        updateViewportPan()
        updateCursor()
        if scrollView.zoomScale <= Self.minimumZoom + 0.01 {
            followCursor = true
        }
    }

    func scrollViewWillBeginZooming(_ scrollView: UIScrollView, with view: UIView?) {
        followCursor = false
        stopFollowAnimation()
    }

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        followCursor = false
        stopFollowAnimation()
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        false
    }

    /// A touch that follows a tap is a press-and-drag in the making. The
    /// one-finger pan must not take its movement as a pointer move or a scroll.
    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        if gestureRecognizer === pointerPan { return !dragHold.isTracking }
        return super.gestureRecognizerShouldBegin(gestureRecognizer)
    }

    private func setup() {
        backgroundColor = .black
        isAccessibilityElement = true
        accessibilityLabel = "Remote desktop"
        modeChanged()

        scrollView.delegate = self
        scrollView.minimumZoomScale = Self.minimumZoom
        scrollView.maximumZoomScale = Self.maximumZoom
        scrollView.bouncesZoom = true
        scrollView.decelerationRate = .fast
        scrollView.showsHorizontalScrollIndicator = false
        scrollView.showsVerticalScrollIndicator = false
        scrollView.contentInsetAdjustmentBehavior = .never
        scrollView.backgroundColor = .black
        addSubview(scrollView)
        // A video view handed back from PiP still carries the last surface's
        // zoom transform.
        videoView.transform = .identity
        scrollView.addSubview(videoView)
        renderer.attach(videoView.displayLayer)

        pointerPan.minimumNumberOfTouches = 1
        pointerPan.maximumNumberOfTouches = 1
        pointerPan.cancelsTouchesInView = false
        pointerPan.delegate = self
        pointerPan.dragThreshold = Self.pointerThreshold
        pointerPan.onStationaryLift = { [weak self] location in
            self?.click(at: location)
        }
        pointerPan.addTarget(self, action: #selector(handlePointerPan(_:)))
        addGestureRecognizer(pointerPan)

        rightClickTap.numberOfTouchesRequired = 2
        rightClickTap.numberOfTapsRequired = 1
        rightClickTap.cancelsTouchesInView = false
        rightClickTap.delegate = self
        rightClickTap.addTarget(self, action: #selector(handleRightClick(_:)))
        addGestureRecognizer(rightClickTap)

        hostScrollPan.minimumNumberOfTouches = 3
        hostScrollPan.maximumNumberOfTouches = 3
        hostScrollPan.cancelsTouchesInView = false
        hostScrollPan.delegate = self
        hostScrollPan.addTarget(self, action: #selector(handleHostScroll(_:)))
        addGestureRecognizer(hostScrollPan)

        dragHold.cancelsTouchesInView = false
        dragHold.delegate = self
        dragHold.movementThreshold = Self.pointerThreshold
        dragHold.isEligible = { [weak self] location in
            guard let self, let last = self.lastTap else { return false }
            return ScreenTapFollowUp.continuesIntoDrag(
                elapsed: CACurrentMediaTime() - last.at,
                distance: hypot(location.x - last.location.x, location.y - last.location.y),
                mode: self.mode(at: location)
            )
        }
        dragHold.addTarget(self, action: #selector(handleDragHold(_:)))
        addGestureRecognizer(dragHold)

        scrollView.panGestureRecognizer.minimumNumberOfTouches = 2
        scrollView.panGestureRecognizer.maximumNumberOfTouches = 2

        setupCursor()
    }

    private func updateInsets() {
        let scaled = CGSize(
            width: fittedSize.width * scrollView.zoomScale,
            height: fittedSize.height * scrollView.zoomScale
        )
        scrollView.contentInset = UIEdgeInsets(
            top: max((viewport.height - scaled.height) / 2, 0),
            left: max((viewport.width - scaled.width) / 2, 0),
            bottom: max((viewport.height - scaled.height) / 2, 0),
            right: max((viewport.width - scaled.width) / 2, 0)
        )
    }

    private func updateViewportPan() {
        scrollView.panGestureRecognizer.isEnabled =
            scrollView.zoomScale > Self.minimumZoom + 0.01
    }

    /// Where a point of this view is on the picture, zoom and pan included.
    /// `clamped` pulls a point off the picture onto its nearest edge.
    private func framePoint(at location: CGPoint, clamped: Bool = false) -> CGPoint? {
        let picture = videoView.convert(videoView.bounds, to: self)
        guard clamped, picture.width > 0, picture.height > 0 else {
            return normalizedPoint(location, inPicture: picture)
        }
        return normalizedPoint(
            CGPoint(
                x: location.x.clamped(to: picture.minX...picture.maxX),
                y: location.y.clamped(to: picture.minY...picture.maxY)
            ),
            inPicture: picture
        )
    }

    @objc private func handlePointerPan(_ gesture: UIPanGestureRecognizer) {
        let location = gesture.location(in: self)
        if gesture.state == .began {
            // Where the finger came down, not where it has got to since.
            let translation = gesture.translation(in: self)
            panMode = mode(at: CGPoint(x: location.x - translation.x, y: location.y - translation.y))
            steeringMode = panMode
        }
        if panMode == .touch {
            handleTouchScroll(gesture)
            return
        }
        switch gesture.state {
        case .began:
            lastFinger = location
            pointerDragging = false
        case .changed:
            let translation = gesture.translation(in: self)
            if !pointerDragging,
               hypot(translation.x, translation.y) >= Self.pointerThreshold {
                pointerDragging = true
                followCursor = true
                lastFinger = location
                return
            }
            guard pointerDragging else { return }
            movePointer(to: location, velocity: gesture.velocity(in: self))
        case .ended, .cancelled, .failed:
            if pointerDragging {
                movePointer(to: location, velocity: gesture.velocity(in: self))
            }
            pointerDragging = false
            lastFinger = nil
        default:
            break
        }
    }

    /// Touch mode: one finger scrolls what it is on, like a touchscreen. The
    /// pointer goes there first, since the host scrolls what is under it.
    private func handleTouchScroll(_ gesture: UIPanGestureRecognizer) {
        let translation = gesture.translation(in: self)
        switch gesture.state {
        case .began:
            let start = gesture.location(in: self)
            let origin = CGPoint(x: start.x - translation.x, y: start.y - translation.y)
            guard let point = framePoint(at: origin) else {
                touchScrolling = false
                return
            }
            touchScrolling = true
            lastTouchScroll = translation
            input.move(toNormalized: point)
        case .changed, .ended:
            guard touchScrolling else { return }
            input.scroll(by: CGSize(
                width: translation.x - lastTouchScroll.x,
                height: translation.y - lastTouchScroll.y
            ))
            lastTouchScroll = translation
            if gesture.state == .ended { touchScrolling = false }
        case .cancelled, .failed:
            touchScrolling = false
        default:
            break
        }
    }

    /// A tap. Trackpad: click where the cursor is. Touch: click where the
    /// finger came down, unless that is off the picture.
    private func click(at location: CGPoint) {
        let now = CACurrentMediaTime()
        let tapMode = mode(at: location)
        steeringMode = tapMode
        switch tapMode {
        case .trackpad:
            input.tap()
            lastTap = (now, location, nil)
        case .touch:
            guard var point = framePoint(at: location) else { return }
            // A double tap is a double click: both land on the first tap.
            if let last = lastTap, let first = last.point,
               ScreenTapFollowUp.repeatsTap(
                   elapsed: now - last.at,
                   distance: hypot(location.x - last.location.x, location.y - last.location.y)
               ) {
                point = first
            }
            input.tap(at: point)
            lastTap = (now, location, point)
        }
        pointerHaptic.impactOccurred(intensity: 0.7)
    }

    @objc private func handleRightClick(_ gesture: UITapGestureRecognizer) {
        guard gesture.state == .ended else { return }
        switch mode(at: gesture.location(in: self)) {
        case .trackpad:
            input.tap(button: .right)
        case .touch:
            guard let point = framePoint(at: gesture.location(in: self)) else { return }
            input.tap(at: point, button: .right)
        }
        rightClickHaptic.impactOccurred()
    }

    @objc private func handleHostScroll(_ gesture: UIPanGestureRecognizer) {
        let translation = gesture.translation(in: self)
        switch gesture.state {
        case .began:
            lastHostScroll = translation
        case .changed, .ended:
            let delta = CGSize(
                width: translation.x - lastHostScroll.x,
                height: translation.y - lastHostScroll.y
            )
            lastHostScroll = translation
            input.scroll(by: delta)
        case .cancelled, .failed:
            lastHostScroll = .zero
        default:
            break
        }
    }

    @objc private func handleDragHold(_ gesture: SecondTapHoldGestureRecognizer) {
        switch gesture.state {
        case .began:
            dragHolding = true
            dragMode = mode(at: gesture.origin)
            steeringMode = dragMode
            // The tap that led here is spent: a third touch starts afresh.
            lastTap = nil
            if dragMode == .touch, let point = framePoint(at: gesture.origin, clamped: true) {
                // Press where the finger came down, then catch up with it.
                input.setDragging(true, at: point)
                dragPointer(to: gesture.location(in: self), velocity: gesture.velocity)
            } else {
                followCursor = true
                lastFinger = gesture.location(in: self)
                input.setDragging(true)
            }
            pointerHaptic.impactOccurred(intensity: 1)
        case .changed:
            dragPointer(to: gesture.location(in: self), velocity: gesture.velocity)
        case .ended, .cancelled, .failed:
            if dragHolding {
                dragPointer(to: gesture.location(in: self), velocity: gesture.velocity)
                input.setDragging(false)
            }
            dragHolding = false
            lastFinger = nil
        default:
            break
        }
    }

    /// A held drag follows the finger: under it in Touch mode, by its travel
    /// in Trackpad mode.
    private func dragPointer(to location: CGPoint, velocity: CGPoint) {
        if dragMode == .touch {
            if let point = framePoint(at: location, clamped: true) {
                input.move(toNormalized: point)
            }
        } else {
            movePointer(to: location, velocity: velocity)
        }
    }

    private func movePointer(to location: CGPoint, velocity: CGPoint) {
        guard let previous = lastFinger,
              fittedSize.width > 0, fittedSize.height > 0,
              scrollView.zoomScale > 0
        else {
            lastFinger = location
            return
        }
        lastFinger = location
        let accelerated = acceleration.apply(
            CGPoint(x: location.x - previous.x, y: location.y - previous.y),
            speed: hypot(velocity.x, velocity.y)
        )
        input.move(byNormalized: CGPoint(
            x: accelerated.x / scrollView.zoomScale / fittedSize.width,
            y: accelerated.y / scrollView.zoomScale / fittedSize.height
        ))
    }

    private func setupCursor() {
        let path = UIBezierPath()
        path.move(to: CGPoint(x: 0.4, y: 0.4))
        path.addLine(to: CGPoint(x: 0.7, y: 11.8))
        path.addLine(to: CGPoint(x: 3.4, y: 9))
        path.addLine(to: CGPoint(x: 5.6, y: 13.9))
        path.addLine(to: CGPoint(x: 8, y: 12.7))
        path.addLine(to: CGPoint(x: 5.9, y: 8.1))
        path.addLine(to: CGPoint(x: 9.9, y: 7.4))
        path.close()
        cursorLayer.bounds = CGRect(x: 0, y: 0, width: 11, height: 15)
        cursorLayer.anchorPoint = .zero
        cursorLayer.path = path.cgPath
        cursorLayer.fillColor = UIColor.white.cgColor
        cursorLayer.strokeColor = UIColor.black.withAlphaComponent(0.85).cgColor
        cursorLayer.lineWidth = 0.8
        cursorLayer.lineJoin = .round
        cursorLayer.isHidden = true
        layer.addSublayer(cursorLayer)
    }

    private func cursorPositionInViewport() -> CGPoint? {
        guard cursorVisible, fittedSize.width > 0, fittedSize.height > 0 else { return nil }
        let local = CGPoint(x: cursor.x * fittedSize.width, y: cursor.y * fittedSize.height)
        return videoView.convert(local, to: self)
    }

    private func updateCursor() {
        guard let position = cursorPositionInViewport() else {
            cursorLayer.isHidden = true
            return
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        cursorLayer.position = position
        cursorLayer.isHidden = !viewport.insetBy(dx: -1, dy: -1).contains(position)
        CATransaction.commit()
    }

    private func revealCursorIfNeeded() {
        // Touch mode puts the cursor under a finger, which is already in view,
        // unless the finger is on a fold's trackpad half.
        guard followCursor, (fold == nil ? input.mode : steeringMode) == .trackpad,
              scrollView.zoomScale > Self.minimumZoom + 0.01,
              !scrollView.isDragging, !scrollView.isZooming,
              let position = cursorPositionInViewport()
        else { return }
        let insetX = min(max(viewport.width * 0.18, 44), 100)
        let insetY = min(max(viewport.height * 0.18, 44), 100)
        let safe = viewport.insetBy(dx: insetX, dy: insetY)
        var target = scrollView.contentOffset
        if position.x < safe.minX { target.x += position.x - safe.minX }
        if position.x > safe.maxX { target.x += position.x - safe.maxX }
        if position.y < safe.minY { target.y += position.y - safe.minY }
        if position.y > safe.maxY { target.y += position.y - safe.maxY }
        let minX = -scrollView.contentInset.left
        let minY = -scrollView.contentInset.top
        let maxX = max(minX, scrollView.contentSize.width - viewport.width + scrollView.contentInset.right)
        let maxY = max(minY, scrollView.contentSize.height - viewport.height + scrollView.contentInset.bottom)
        target.x = target.x.clamped(to: minX...maxX)
        target.y = target.y.clamped(to: minY...maxY)
        if target != scrollView.contentOffset {
            if UIAccessibility.isReduceMotionEnabled {
                scrollView.setContentOffset(target, animated: false)
            } else {
                followTarget = target
                startFollowAnimation()
            }
        } else {
            stopFollowAnimation()
        }
    }

    private func startFollowAnimation() {
        guard followDisplayLink == nil else { return }
        let link = CADisplayLink(target: self, selector: #selector(stepFollowAnimation))
        link.preferredFrameRateRange = CAFrameRateRange(
            minimum: 30,
            maximum: 120,
            preferred: 120
        )
        link.add(to: .main, forMode: .common)
        followDisplayLink = link
    }

    private func stopFollowAnimation() {
        followDisplayLink?.invalidate()
        followDisplayLink = nil
        followTarget = nil
    }

    @objc private func stepFollowAnimation() {
        guard let target = followTarget,
              !scrollView.isDragging, !scrollView.isZooming
        else {
            stopFollowAnimation()
            return
        }
        let current = scrollView.contentOffset
        let next = CGPoint(
            x: current.x + (target.x - current.x) * 0.28,
            y: current.y + (target.y - current.y) * 0.28
        )
        if hypot(next.x - target.x, next.y - target.y) < 0.35 {
            scrollView.setContentOffset(target, animated: false)
            stopFollowAnimation()
        } else {
            scrollView.setContentOffset(next, animated: false)
        }
    }
}

private struct ScreenPointerAcceleration {
    var base: CGFloat
    var maximum: CGFloat
    var startsAt: CGFloat
    var endsAt: CGFloat

    static let standard = ScreenPointerAcceleration(
        base: 1.8,
        maximum: 3,
        startsAt: 260,
        endsAt: 1_500
    )

    func apply(_ delta: CGPoint, speed: CGFloat) -> CGPoint {
        let gain: CGFloat
        if !speed.isFinite || speed <= startsAt {
            gain = base
        } else if speed >= endsAt {
            gain = maximum
        } else {
            let progress = (speed - startsAt) / (endsAt - startsAt)
            let eased = progress * progress * (3 - 2 * progress)
            gain = base + (maximum - base) * eased
        }
        return CGPoint(x: delta.x * gain, y: delta.y * gain)
    }
}

/// Recognizes only the second touch after a completed single tap, once it is
/// held for 200 ms or starts to move: button down, and its movement drags. A
/// quick second tap that does neither remains a normal click.
private final class SecondTapHoldGestureRecognizer: UIGestureRecognizer {
    /// Asked with where a touch landed: does it follow a tap closely enough?
    var isEligible: ((CGPoint) -> Bool)?
    /// Travel that starts the drag before the hold is up.
    var movementThreshold: CGFloat = 8
    private(set) var velocity = CGPoint.zero
    /// Where the tracked touch came down.
    private(set) var origin = CGPoint.zero
    /// A touch that may yet become a drag is down.
    var isTracking: Bool { tracked != nil }

    private var tracked: UITouch?
    private var previous = CGPoint.zero
    private var previousAt: TimeInterval = 0
    private var holdWork: DispatchWorkItem?

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        guard tracked == nil, touches.count == 1, event.allTouches?.count == 1,
              let touch = touches.first, isEligible?(touch.location(in: view)) == true
        else {
            state = .failed
            return
        }
        tracked = touch
        origin = touch.location(in: view)
        previous = origin
        previousAt = touch.timestamp
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.state == .possible else { return }
            self.state = .began
        }
        holdWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2, execute: work)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let tracked, touches.contains(tracked) else { return }
        let next = tracked.location(in: view)
        let dt = max(tracked.timestamp - previousAt, 0.001)
        velocity = CGPoint(x: (next.x - previous.x) / dt, y: (next.y - previous.y) / dt)
        previous = next
        previousAt = tracked.timestamp
        if state == .possible {
            // Double-tap-and-drag: no need to wait out the hold.
            if hypot(next.x - origin.x, next.y - origin.y) >= movementThreshold {
                state = .began
            }
        } else if state == .began || state == .changed {
            state = .changed
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let tracked, touches.contains(tracked) else { return }
        state = state == .began || state == .changed ? .ended : .failed
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) {
        state = .cancelled
    }

    override func reset() {
        holdWork?.cancel()
        holdWork = nil
        tracked = nil
        velocity = .zero
    }
}

private extension Comparable {
    func clamped(to range: ClosedRange<Self>) -> Self {
        min(max(self, range.lowerBound), range.upperBound)
    }
}
