// A live screen share that outlives its viewer. The stream, decoder and video
// layer live here so Picture in Picture keeps playing once the viewer is
// dismissed, and restoring from PiP presents the viewer on the same stream.

@preconcurrency import AVFoundation
@preconcurrency import AVKit
import SwiftUI

/// The one live share. Held here rather than by its viewer so it keeps
/// playing in PiP after the viewer is dismissed.
@MainActor
@Observable
final class ScreenShareCenter {
    static let shared = ScreenShareCenter()

    private(set) var share: ScreenShareSession?

    /// Present the screen viewer for `deviceId` — reusing the live share
    /// (pulling it back out of PiP) when it's already this device's.
    /// `pictureInPicture` goes straight to PiP instead, leaving a share that's
    /// already there as it is.
    func open(deviceId: String, model: AppModel, pictureInPicture: Bool = false) {
        if let share {
            if share.deviceId == deviceId, !share.failed, share.status != "Stopped" {
                if pictureInPicture {
                    share.requestPictureInPicture()
                } else {
                    share.showViewer()
                }
                return
            }
            Task { await end(share) }
        }
        let share = ScreenShareSession(deviceId: deviceId, model: model,
                                       pictureInPicture: pictureInPicture)
        self.share = share
        share.start()
    }

    func end(_ share: ScreenShareSession) async {
        await share.end()
        if self.share === share {
            self.share = nil
        }
    }

    /// Signing out ends whatever is still playing.
    func endAll() {
        guard let share else { return }
        self.share = nil
        Task { await share.end() }
    }
}

@MainActor
@Observable
final class ScreenShareSession: Identifiable {
    let deviceId: String
    let preview: Bool
    let renderer = H264VideoRenderer()
    let input = ScreenInputController()
    /// PiP plays from this layer, so it can't belong to a viewer that is
    /// dismissed while PiP is up.
    @ObservationIgnored let videoView = SampleBufferView()

    private(set) var status = "Connecting…"
    private(set) var failed = false
    private(set) var videoSize: CGSize?
    private(set) var controlling = false
    /// The host's monitors. Displays it made for shares are not listed.
    private(set) var displays: [ScreenDisplay] = []
    private(set) var requestedDisplayId: UInt32?
    /// Waiting on the user to pick mirror, mirror fitted or new display; the
    /// viewer shows `ScreenDisplayPrompt` and answers with `chooseDisplay`.
    private(set) var choosingDisplay = false
    /// What this host can do (`ScreenDisplayPlan.choices`).
    private(set) var displayChoices: [ScreenDisplayChoice] = []
    /// Decided once per share (or changed via `switchDisplayMode`), so a
    /// reconnect or a display switch doesn't ask again.
    private(set) var displayChoice: ScreenDisplayChoice?
    /// The display the host made for this share, while it is on one.
    private(set) var virtualDisplay: ScreenVirtualDisplay?
    /// App Mode state: running Mac apps, currently staged app/window, and
    /// Accessibility permission / transient error feedback.
    private(set) var runningApps: [ScreenApp] = []
    private(set) var stagedAppPid: Int32?
    private(set) var stagedWindowId: UInt32?
    private(set) var stagedAppName: String?
    private(set) var appAccessibilityGranted = true
    private(set) var appModeError: String?
    private(set) var isSwitchingApp = false
    private(set) var switchingAppPid: Int32?
    private(set) var streamStats: ScreenStreamStats?
    private(set) var viewerPresented = true
    private(set) var pipPossible = false
    /// Connecting straight into PiP with no viewer. Whoever launched it keeps
    /// `videoView` on screen meanwhile (`ScreenPiPLaunchSurface`), since PiP
    /// only starts from a layer that's in the window.
    private(set) var launchingPiP = false

    /// What went wrong, for the viewer to explain.
    var failure: ScreenShareFailure? { failed ? ScreenShareFailure(message: status) : nil }

    @ObservationIgnored private weak var model: AppModel?
    @ObservationIgnored private let displayId: UInt32?
    @ObservationIgnored private var runTask: Task<Void, Never>?
    @ObservationIgnored private var activeRunID: UUID?
    @ObservationIgnored private var sessionId: String?
    @ObservationIgnored private var displayAnswer: CheckedContinuation<ScreenDisplayChoice?, Never>?
    /// The view the picture has to fill, as the viewer last laid it out.
    @ObservationIgnored private var viewport: CGSize?
    /// The viewport the host's display was last asked to fit.
    @ObservationIgnored private var sentViewport: CGSize?
    @ObservationIgnored private var resizeTask: Task<Void, Never>?
    @ObservationIgnored private let appIconCache = ScreenAppIconCache()
    @ObservationIgnored private var appRefreshTask: Task<Void, Never>?
    @ObservationIgnored private var activeAppRefreshID: UUID?
    @ObservationIgnored private var appSwitchTask: Task<Void, Never>?
    @ObservationIgnored private var activeAppSwitchID: UUID?
    @ObservationIgnored private var appErrorClearTask: Task<Void, Never>?
    @ObservationIgnored private var statsAccumulator = ScreenStreamStatsAccumulator()
    @ObservationIgnored private var pip: ScreenPiPBridge?
    /// Set between PiP's restore request and its stop, so the stop reads as
    /// "back to the viewer" rather than "closed".
    @ObservationIgnored private var restoringFromPiP = false
    /// PiP's restore waits on this until the viewer is actually up.
    @ObservationIgnored private var pendingRestore: ((Bool) -> Void)?
    @ObservationIgnored private var viewerOnScreen = false
    @ObservationIgnored private var ended = false
    /// Pop out into PiP as soon as there's a picture to show.
    @ObservationIgnored private var wantsPiP = false
    @ObservationIgnored private var launchFallback: Task<Void, Never>?

    init(deviceId: String, model: AppModel, preview: Bool = false, displayId: UInt32? = nil,
         pictureInPicture: Bool = false) {
        self.deviceId = deviceId
        self.model = model
        self.preview = preview
        self.displayId = displayId
        requestedDisplayId = displayId
        renderer.attach(videoView.displayLayer)
        if !preview, AVPictureInPictureController.isPictureInPictureSupported() {
            pip = ScreenPiPBridge(layer: videoView.displayLayer, session: self)
            if pictureInPicture {
                wantsPiP = true
                launchingPiP = true
                viewerPresented = false
            }
        }
    }

    var pipSupported: Bool { pip != nil }

    /// The host's name, for the display prompt.
    var deviceName: String? { model?.deviceName(deviceId) }

    func start() {
        answerDisplayPrompt(nil)
        runTask?.cancel()
        runTask = Task { await run() }
    }

    /// Final teardown: PiP closes and nothing brings the viewer back.
    func end() async {
        ended = true
        viewerPresented = false
        launchingPiP = false
        launchFallback?.cancel()
        pendingRestore?(false)
        pendingRestore = nil
        pip?.stop()
        await stop()
    }

    private func stop() async {
        runTask?.cancel()
        runTask = nil
        activeRunID = nil
        resizeTask?.cancel()
        resizeTask = nil
        clearAppModeState()
        answerDisplayPrompt(nil)
        virtualDisplay = nil
        input.stop()
        renderer.invalidate()
        controlling = false
        let sessionToStop = sessionId
        sessionId = nil
        guard let sessionToStop, let signalling = model?.screenSignalling(for: deviceId) else { return }
        await signalling.stopScreen(preview: preview, sessionId: sessionToStop)
    }

    /// Mirroring only: a share on its own display has no other to show.
    func showNextDisplay() {
        guard displays.count > 1, virtualDisplay == nil else { return }
        let next: UInt32
        if let current = requestedDisplayId,
           let index = displays.firstIndex(where: { $0.id == current }) {
            next = displays[(index + 1) % displays.count].id
        } else {
            next = displays[0].id
        }
        Task {
            status = "Switching screen…"
            await stop()
            requestedDisplayId = next
            statsAccumulator.reset()
            streamStats = nil
            start()
        }
    }

    static func canSwitchDisplayMode(
        to mode: ScreenDisplayChoice,
        from current: ScreenDisplayChoice?,
        available: [ScreenDisplayChoice],
        preview: Bool
    ) -> Bool {
        !preview && mode != current && available.contains(mode)
    }

    /// Switch between available display modes (`.mirror`, `.mirrorFitted`,
    /// `.newDisplay`, `.appMode`) on the fly during an active share.
    func switchDisplayMode(_ mode: ScreenDisplayChoice) {
        guard Self.canSwitchDisplayMode(
            to: mode,
            from: displayChoice,
            available: displayChoices,
            preview: preview
        ) else { return }
        displayChoice = mode
        status = "Switching display…"
        Task {
            await stop()
            sentViewport = nil
            statsAccumulator.reset()
            streamStats = nil
            start()
        }
    }

    // MARK: App mode

    /// Cached icon image for `app`, keyed by `bundleId ?? "\(pid)"`.
    func appIcon(for app: ScreenApp) -> UIImage? {
        appIconCache.image(for: app)
    }

    /// Stage `app` (and optionally a specific `windowId`) onto the App Mode
    /// virtual display, refreshing the app list afterward.
    func selectApp(_ app: ScreenApp, windowId: UInt32? = nil) {
        guard displayChoice == .appMode,
              let currentSessionId = sessionId,
              let signalling = model?.screenSignalling(for: deviceId)
        else { return }
        let targetWindowId = windowId ?? app.windows.first?.windowId
        performAppFocus(
            sessionId: currentSessionId,
            signalling: signalling,
            pid: app.pid,
            windowId: targetWindowId,
            fallbackApp: app
        )
    }

    /// Unstage the currently focused app from the App Mode virtual display.
    func unstageApp() {
        guard displayChoice == .appMode,
              let currentSessionId = sessionId,
              let signalling = model?.screenSignalling(for: deviceId)
        else { return }
        performAppFocus(
            sessionId: currentSessionId,
            signalling: signalling,
            pid: nil,
            windowId: nil,
            fallbackApp: nil
        )
    }

    func dismissAppModeError() {
        appErrorClearTask?.cancel()
        appErrorClearTask = nil
        appModeError = nil
    }

    private func performAppFocus(
        sessionId currentSessionId: String,
        signalling: ScreenSignalling,
        pid: Int32?,
        windowId: UInt32?,
        fallbackApp: ScreenApp?
    ) {
        appSwitchTask?.cancel()
        let switchID = UUID()
        activeAppSwitchID = switchID
        isSwitchingApp = true
        switchingAppPid = pid
        dismissAppModeError()

        appSwitchTask = Task { [weak self] in
            guard let self else { return }
            defer {
                if self.activeAppSwitchID == switchID {
                    self.activeAppSwitchID = nil
                    self.isSwitchingApp = false
                    self.switchingAppPid = nil
                }
            }
            do {
                let result = try await signalling.focusApp(
                    sessionId: currentSessionId,
                    pid: pid,
                    windowId: windowId
                )
                guard !Task.isCancelled,
                      self.sessionId == currentSessionId,
                      self.displayChoice == .appMode
                else { return }
                self.applyFocusResult(result, fallbackApp: fallbackApp)
                _ = await self.refreshApps(sessionId: currentSessionId)
            } catch is CancellationError {
                return
            } catch {
                guard !Task.isCancelled,
                      self.sessionId == currentSessionId,
                      self.displayChoice == .appMode
                else { return }
                self.setAppModeError(error.localizedDescription)
            }
        }
    }

    private func startAppRefreshLoopIfNeeded() {
        guard displayChoice == .appMode,
              let currentSessionId = sessionId,
              viewerOnScreen,
              appRefreshTask == nil
        else { return }
        let refreshID = UUID()
        activeAppRefreshID = refreshID
        appRefreshTask = Task { [weak self] in
            defer {
                if let self, self.activeAppRefreshID == refreshID {
                    self.activeAppRefreshID = nil
                    self.appRefreshTask = nil
                }
            }
            while !Task.isCancelled {
                guard let self,
                      self.displayChoice == .appMode,
                      self.sessionId == currentSessionId,
                      self.viewerOnScreen
                else { break }
                let keepPolling = await self.refreshApps(sessionId: currentSessionId)
                guard keepPolling, !Task.isCancelled else { break }
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }

    private func stopAppRefreshLoop() {
        appRefreshTask?.cancel()
        appRefreshTask = nil
        activeAppRefreshID = nil
    }

    private func clearAppModeState() {
        stopAppRefreshLoop()
        appSwitchTask?.cancel()
        appSwitchTask = nil
        activeAppSwitchID = nil
        appErrorClearTask?.cancel()
        appErrorClearTask = nil
        runningApps = []
        stagedAppPid = nil
        stagedWindowId = nil
        stagedAppName = nil
        appAccessibilityGranted = true
        appModeError = nil
        isSwitchingApp = false
        switchingAppPid = nil
    }

    private func refreshApps(sessionId currentSessionId: String) async -> Bool {
        guard let signalling = model?.screenSignalling(for: deviceId) else { return false }
        do {
            let result = try await signalling.listApps(sessionId: currentSessionId)
            guard !Task.isCancelled,
                  self.sessionId == currentSessionId,
                  self.displayChoice == .appMode
            else { return false }
            applyAppsResult(result)
            return true
        } catch is CancellationError {
            return false
        } catch let RelayError.rpc(message) where message.hasPrefix("unknown method: ") {
            guard !Task.isCancelled,
                  self.sessionId == currentSessionId,
                  self.displayChoice == .appMode
            else { return false }
            setAppModeError("Update Zeron on your Mac to use App mode.")
            return false
        } catch {
            guard !Task.isCancelled,
                  self.sessionId == currentSessionId,
                  self.displayChoice == .appMode
            else { return false }
            setAppModeError(error.localizedDescription)
            return true
        }
    }

    private func applyAppsResult(_ result: ListScreenAppsResult) {
        appIconCache.warm(apps: result.apps)
        runningApps = result.apps
        appAccessibilityGranted = result.accessibilityGranted

        if let staged = result.apps.first(where: { app in app.windows.contains(where: \.staged) }),
           let window = staged.windows.first(where: \.staged) {
            stagedAppPid = staged.pid
            stagedWindowId = window.windowId
            stagedAppName = staged.name
        } else if !isSwitchingApp {
            let stillRunningWithoutWindow = stagedWindowId == nil
                && stagedAppPid != nil
                && result.apps.contains(where: { $0.pid == stagedAppPid })
            if !stillRunningWithoutWindow {
                stagedAppPid = nil
                stagedWindowId = nil
                stagedAppName = nil
            }
        }
    }

    private func applyFocusResult(_ result: FocusScreenAppResult, fallbackApp: ScreenApp?) {
        if result.staged {
            stagedAppPid = result.pid ?? fallbackApp?.pid
            stagedWindowId = result.windowId
            stagedAppName = result.appName ?? fallbackApp?.name
        } else {
            stagedAppPid = nil
            stagedWindowId = nil
            stagedAppName = nil
        }
    }

    private func setAppModeError(_ message: String) {
        appModeError = message
        appErrorClearTask?.cancel()
        appErrorClearTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(5))
            guard !Task.isCancelled else { return }
            self?.appModeError = nil
        }
    }

    // MARK: Display choice

    /// The prompt's answer. `remember` keeps it for this host.
    func chooseDisplay(_ choice: ScreenDisplayChoice, remember: Bool) {
        if remember {
            ScreenDisplayPreferences.remember(choice, for: deviceId)
        }
        answerDisplayPrompt(choice)
    }

    /// Nil when the share was stopped or restarted before an answer: whatever
    /// cancels a run answers its prompt first.
    private func askForDisplay() async -> ScreenDisplayChoice? {
        await withCheckedContinuation { continuation in
            displayAnswer = continuation
            choosingDisplay = true
        }
    }

    private func answerDisplayPrompt(_ choice: ScreenDisplayChoice?) {
        choosingDisplay = false
        displayAnswer?.resume(returning: choice)
        displayAnswer = nil
    }

    /// Mirror, mirror fitted or new display, for this share. Asks at most once.
    private func resolveDisplayChoice(listed: ListDisplaysResult?) async throws -> ScreenDisplayChoice {
        if let displayChoice { return displayChoice }
        displayChoices = ScreenDisplayPlan.choices(for: listed)
        let plan = ScreenDisplayPlan.plan(
            listed: listed,
            remembered: ScreenDisplayPreferences.choice(for: deviceId),
            canAsk: !launchingPiP
        )
        let choice: ScreenDisplayChoice
        switch plan {
        case let .use(decided):
            choice = decided
        case .ask:
            guard let answered = await askForDisplay() else { throw CancellationError() }
            choice = answered
        }
        displayChoice = choice
        return choice
    }

    /// Start the share on the chosen kind of display. A host still running a
    /// share of the other kind (this phone's last one, inside its grace) hands
    /// that back instead; end it and start over, once.
    private func startShare(
        _ choice: ScreenDisplayChoice,
        signalling: ScreenSignalling
    ) async throws -> (ScreenStart, viewport: CGSize?) {
        let viewport = choice == .mirror ? nil : (self.viewport ?? ScreenViewport.ofKeyWindow())
        let wantsOwnDisplay = viewport != nil
        // The monitor to fit is the one this share would otherwise mirror.
        let fitted = wantsOwnDisplay && choice == .mirrorFitted
        func start() async throws -> ScreenStart {
            try await signalling.startScreen(
                preview: preview,
                displayId: wantsOwnDisplay && !fitted ? nil : requestedDisplayId ?? displayId,
                viewport: viewport,
                fitPhysical: fitted
            )
        }
        let first = try await start()
        let matches = (first.virtualDisplay != nil) == wantsOwnDisplay
            && (first.fittedMirror ?? false) == fitted
        guard !preview, !matches else { return (first, viewport) }
        await signalling.stopScreen(preview: preview, sessionId: first.sessionId)
        try Task.checkCancellation()
        return (try await start(), viewport)
    }

    // MARK: Viewport

    /// The viewer laid out: `size` is the room the picture has, in points. A
    /// share on its own display has that display refitted, once the size has
    /// held still (a rotation or a fold passes through many).
    func viewportChanged(_ size: CGSize) {
        guard let size = ScreenViewport.wire(size), size != viewport else { return }
        viewport = size
        scheduleResize()
    }

    private func scheduleResize() {
        resizeTask?.cancel()
        guard virtualDisplay != nil, let sessionId, let viewport, viewport != sentViewport else { return }
        resizeTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(350))
            guard !Task.isCancelled, let self, self.sessionId == sessionId,
                  let signalling = self.model?.screenSignalling(for: self.deviceId)
            else { return }
            self.sentViewport = viewport
            if let display = await signalling.resizeDisplay(sessionId: sessionId, viewport: viewport),
               self.sessionId == sessionId {
                self.virtualDisplay = display
            }
        }
    }

    // MARK: Viewer + Picture in Picture

    /// Bring the viewer back, pulling the stream out of PiP if it's there.
    func showViewer() {
        viewerPresented = true
        if pip?.isActive == true {
            restoringFromPiP = true
            pip?.stop()
        }
    }

    func viewerDismissed() {
        viewerPresented = false
    }

    /// Pop an existing share out into PiP. PiP can only start from a layer
    /// that's on screen, so the viewer is up until then.
    func requestPictureInPicture() {
        guard pip != nil, pip?.isActive != true, !launchingPiP else { return }
        wantsPiP = true
        viewerPresented = true
        startRequestedPiP()
    }

    /// The viewer is on screen again; PiP can finish animating back into it.
    func viewerAppeared() {
        viewerOnScreen = true
        pendingRestore?(true)
        pendingRestore = nil
        startRequestedPiP()
        startAppRefreshLoopIfNeeded()
    }

    func viewerDisappeared() {
        viewerOnScreen = false
        stopAppRefreshLoop()
    }

    func startPictureInPicture() {
        pip?.start()
    }

    /// Waits on frames actually flowing (the first stats reading), not just
    /// "Live": starting PiP on an empty layer opens a black window.
    private func startRequestedPiP() {
        guard wantsPiP, viewerOnScreen || launchingPiP, streamStats != nil else { return }
        guard pipPossible else {
            // The launch surface may have left the screen (navigated away);
            // don't strand a share nobody can see.
            if launchingPiP, launchFallback == nil {
                launchFallback = Task { [weak self] in
                    try? await Task.sleep(for: .seconds(2))
                    guard !Task.isCancelled else { return }
                    self?.fallBackToViewer()
                }
            }
            return
        }
        wantsPiP = false
        launchFallback?.cancel()
        launchFallback = nil
        pip?.start()
    }

    /// A launch straight into PiP that couldn't get there shows the viewer
    /// instead — with the picture, or with whatever went wrong.
    private func fallBackToViewer() {
        guard launchingPiP, !ended else { return }
        launchingPiP = false
        wantsPiP = false
        launchFallback?.cancel()
        launchFallback = nil
        viewerPresented = true
    }

    fileprivate func pipPossibleChanged(_ possible: Bool) {
        pipPossible = possible
        startRequestedPiP()
    }

    fileprivate func pipDidStart() {
        launchingPiP = false
        launchFallback?.cancel()
        launchFallback = nil
        // Out of the way, so the rest of the app is usable under the PiP window.
        viewerPresented = false
    }

    fileprivate func pipFailedToStart() {
        fallBackToViewer()
    }

    fileprivate func pipRestore(_ completion: @escaping (Bool) -> Void) {
        guard !ended else {
            completion(false)
            return
        }
        restoringFromPiP = true
        viewerPresented = true
        if viewerOnScreen {
            completion(true)
        } else {
            pendingRestore = completion
        }
    }

    fileprivate func pipDidStop() {
        if restoringFromPiP {
            restoringFromPiP = false
            return
        }
        // Closed from the PiP window itself: nothing is watching any more.
        guard !ended, !viewerPresented else { return }
        Task { await ScreenShareCenter.shared.end(self) }
    }

    // MARK: Stream

    private func run() async {
        guard let signalling = model?.screenSignalling(for: deviceId) else {
            status = model?.isDemo == true ? "Screen sharing isn't available in the demo." : "Not connected"
            failed = true
            fallBackToViewer()
            return
        }
        let runID = UUID()
        activeRunID = runID
        failed = false
        status = "Connecting…"
        let videoRenderer = renderer
        videoRenderer.invalidate()
        var openedSessionID: String?
        let core = model?.client
        let client = ScreenP2PClient(bearerProvider: { try? await core?.edgeBearer() }) {
            let metrics = videoRenderer.drainPressureMetrics()
            return ScreenWire.ViewerPressure(
                decodeDropped: UInt32(clamping: metrics.decodeDroppedFrames),
                renderDropped: UInt32(clamping:
                    metrics.displayDroppedFrames + metrics.displayBackpressuredFrames),
                queueDropped: UInt32(clamping: metrics.ingressDroppedFrames),
                decodeLatencyMicros: UInt32(clamping: metrics.decodeLatencyMicrosMax)
            )
        }
        let rendererEvents = Task { @MainActor in
            for await event in videoRenderer.events {
                guard activeRunID == runID, !Task.isCancelled else { return }
                switch event {
                case .requestIDR:
                    await client.requestKeyframe()
                case let .failed(message):
                    status = message
                    failed = true
                    await client.close()
                    return
                }
            }
        }
        do {
            var listed: ListDisplaysResult?
            if !preview, displays.isEmpty || displayChoice == nil {
                listed = await signalling.listDisplays()
            }
            if let listed {
                displays = listed.displays.filter { $0.isVirtual != true }.sorted { lhs, rhs in
                    if lhs.isDefault != rhs.isDefault { return lhs.isDefault }
                    return lhs.id < rhs.id
                }
                if requestedDisplayId == nil {
                    requestedDisplayId = displays.first(where: \.isDefault)?.id
                        ?? displays.first?.id
                }
            }
            let choice = preview ? .mirror : try await resolveDisplayChoice(listed: listed)
            try Task.checkCancellation()
            guard activeRunID == runID else { throw CancellationError() }
            let (start, askedViewport) = try await startShare(choice, signalling: signalling)
            openedSessionID = start.sessionId
            try Task.checkCancellation()
            guard activeRunID == runID else { throw CancellationError() }
            sessionId = start.sessionId
            virtualDisplay = start.virtualDisplay
            sentViewport = askedViewport
            // The view may have changed while the host was making the display.
            scheduleResize()
            startAppRefreshLoopIfNeeded()
            try await client.connect(sdp: start.offer.sdp)
            try Task.checkCancellation()
            guard activeRunID == runID else { throw CancellationError() }
            await signalling.sendScreenAnswer(
                sessionId: start.sessionId,
                sdp: "v=0\r\na=setup:active\r\n"
            )
            try Task.checkCancellation()
            guard activeRunID == runID else { throw CancellationError() }
            status = "Live"
            // Previews are watch-only; shares over QUIC take remote control.
            if !preview, await client.supportsInput {
                controlling = true
                input.start(client: client)
            }
            while !Task.isCancelled {
                let message = try await client.readMessage()
                try Task.checkCancellation()
                guard activeRunID == runID else { throw CancellationError() }
                switch message {
                case let .config(config):
                    videoSize = CGSize(width: Int(config.width), height: Int(config.height))
                    videoRenderer.configure(config)
                    // Capture-tier changes reset frame ids and decoder state.
                    // Ask after applying the new parameter sets so an IDR
                    // cannot be stranded behind the transition.
                    await client.requestKeyframe()
                case let .frame(frame):
                    videoRenderer.submit(frame)
                    if let latest = statsAccumulator.record(
                        bytes: frame.data.count,
                        at: CACurrentMediaTime()
                    ) {
                        streamStats = latest
                        startRequestedPiP()
                    }
                case let .cursorPosition(x, y, visible):
                    guard !preview, let videoSize else { break }
                    input.updateAuthoritativeCursor(
                        x: x,
                        y: y,
                        visible: visible,
                        videoSize: videoSize
                    )
                case .goodbye:
                    status = "Stopped"
                case let .error(err):
                    status = err
                    failed = true
                }
                if status == "Stopped" || failed { break }
            }
        } catch {
            if activeRunID == runID, !failed, !Task.isCancelled {
                status = error.localizedDescription
                failed = true
            }
        }
        rendererEvents.cancel()
        await client.close()
        if let openedSessionID {
            await signalling.stopScreen(
                preview: preview,
                sessionId: openedSessionID
            )
        }
        if activeRunID == runID {
            activeRunID = nil
            if sessionId == openedSessionID {
                sessionId = nil
                virtualDisplay = nil
            }
            stopAppRefreshLoop()
            input.stop()
            controlling = false
            videoRenderer.invalidate()
            fallBackToViewer()
        }
    }
}

/// Holds a share's video view on screen, at whatever size it's given, while
/// the share connects straight into PiP — the PiP window grows out of it.
struct ScreenPiPLaunchSurface: UIViewRepresentable {
    let videoView: SampleBufferView

    func makeUIView(context: Context) -> LaunchHostView {
        LaunchHostView(videoView: videoView)
    }

    func updateUIView(_ host: LaunchHostView, context: Context) {
        host.adopt()
    }

    static func dismantleUIView(_ host: LaunchHostView, coordinator: Void) {
        host.release()
    }

    final class LaunchHostView: UIView {
        private let videoView: SampleBufferView

        init(videoView: SampleBufferView) {
            self.videoView = videoView
            super.init(frame: .zero)
            clipsToBounds = true
            adopt()
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError("not from a nib") }

        func adopt() {
            guard videoView.superview !== self else { return }
            // No black tile in the toolbar while it connects; the viewer
            // paints its own black behind the video.
            videoView.displayLayer.backgroundColor = nil
            videoView.transform = .identity
            addSubview(videoView)
            setNeedsLayout()
        }

        /// Only if it's still ours: the viewer may have taken it since.
        func release() {
            if videoView.superview === self {
                videoView.removeFromSuperview()
            }
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            if videoView.superview === self {
                videoView.frame = bounds
            }
        }
    }
}

/// AVKit's delegate surface for the session's PiP window. Live content: no
/// seeking, never paused.
@MainActor
private final class ScreenPiPBridge: NSObject, @MainActor AVPictureInPictureControllerDelegate,
    AVPictureInPictureSampleBufferPlaybackDelegate {
    private weak var session: ScreenShareSession?
    private var controller: AVPictureInPictureController?
    private var possibleObservation: NSKeyValueObservation?

    init(layer: AVSampleBufferDisplayLayer, session: ScreenShareSession) {
        self.session = session
        super.init()
        // PiP only keeps running in the background under a playback session;
        // mixing leaves whatever else is playing alone.
        try? AVAudioSession.sharedInstance().setCategory(
            .playback, mode: .moviePlayback, options: [.mixWithOthers]
        )
        let controller = AVPictureInPictureController(contentSource: .init(
            sampleBufferDisplayLayer: layer,
            playbackDelegate: self
        ))
        controller.delegate = self
        controller.requiresLinearPlayback = true
        possibleObservation = controller.observe(
            \.isPictureInPicturePossible,
            options: [.initial, .new]
        ) { [weak self] controller, _ in
            let possible = controller.isPictureInPicturePossible
            Task { @MainActor in self?.session?.pipPossibleChanged(possible) }
        }
        self.controller = controller
    }

    var isActive: Bool { controller?.isPictureInPictureActive == true }

    func start() {
        guard let controller, controller.isPictureInPicturePossible else { return }
        try? AVAudioSession.sharedInstance().setActive(true)
        controller.startPictureInPicture()
    }

    func stop() {
        guard let controller, controller.isPictureInPictureActive else { return }
        controller.stopPictureInPicture()
    }

    private func releaseAudioSession() {
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    // MARK: AVPictureInPictureControllerDelegate

    func pictureInPictureControllerDidStartPictureInPicture(
        _ pictureInPictureController: AVPictureInPictureController
    ) {
        session?.pipDidStart()
    }

    func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        failedToStartPictureInPictureWithError error: Error
    ) {
        releaseAudioSession()
        session?.pipFailedToStart()
    }

    func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        restoreUserInterfaceForPictureInPictureStopWithCompletionHandler completionHandler:
            @escaping (Bool) -> Void
    ) {
        guard let session else {
            completionHandler(false)
            return
        }
        session.pipRestore(completionHandler)
    }

    func pictureInPictureControllerDidStopPictureInPicture(
        _ pictureInPictureController: AVPictureInPictureController
    ) {
        releaseAudioSession()
        session?.pipDidStop()
    }

    // MARK: AVPictureInPictureSampleBufferPlaybackDelegate

    nonisolated func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        setPlaying playing: Bool
    ) {}

    nonisolated func pictureInPictureControllerTimeRangeForPlayback(
        _ pictureInPictureController: AVPictureInPictureController
    ) -> CMTimeRange {
        CMTimeRange(start: .negativeInfinity, duration: .positiveInfinity)
    }

    nonisolated func pictureInPictureControllerIsPlaybackPaused(
        _ pictureInPictureController: AVPictureInPictureController
    ) -> Bool {
        false
    }

    nonisolated func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        didTransitionToRenderSize newRenderSize: CMVideoDimensions
    ) {}

    nonisolated func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        skipByInterval skipInterval: CMTime,
        completion completionHandler: @escaping () -> Void
    ) {
        completionHandler()
    }
}
