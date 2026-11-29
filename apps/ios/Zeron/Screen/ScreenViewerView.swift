import SwiftUI

struct ScreenViewerView: View {
    let session: ScreenShareSession

    @State private var keyboardVisible = false
    /// Whether the App Mode bottom dock is tucked down into its compact pill.
    @State private var appDockCollapsed = false
    /// The fold where it crosses the surface. Empty off an iPhone Duo.
    @State private var foldReading = ScreenFoldReading()
    @State private var posture = ScreenFoldPosture.unknown
    /// The safe area, less the keyboard while it is up, in global coordinates.
    @State private var safeFrame = CGRect.zero

    private var showsAppDock: Bool {
        session.displayChoice == .appMode && !session.choosingDisplay
    }

    /// The mirrored monitor's number, when the host has another to show.
    private var mirroredDisplay: (number: Int, count: Int)? {
        guard session.displayChoice == .mirror, session.virtualDisplay == nil, session.displays.count > 1 else {
            return nil
        }
        let index = session.displays.firstIndex { $0.id == session.requestedDisplayId } ?? 0
        return (index + 1, session.displays.count)
    }

    /// A half-folded iPhone Duo's two halves, in the surface's coordinates:
    /// the display on the far one, a trackpad on the near one. Nil for the
    /// usual full-screen viewer.
    private var fold: ScreenFoldPanes? {
        ScreenFoldLayout.panes(
            in: foldReading.frame.size,
            divisions: foldReading.divisions,
            posture: posture
        )
    }

    /// The safe area in the surface's coordinates: all of it, until it is read.
    private var safeArea: CGRect {
        guard !safeFrame.isEmpty else { return CGRect(origin: .zero, size: foldReading.frame.size) }
        return safeFrame.offsetBy(dx: -foldReading.frame.minX, dy: -foldReading.frame.minY)
    }

    /// A rect of the surface, where everything laid out in the safe area sees it.
    private func inSafeArea(_ rect: CGRect) -> CGRect {
        guard !safeFrame.isEmpty else { return rect }
        return rect.offsetBy(
            dx: foldReading.frame.minX - safeFrame.minX,
            dy: foldReading.frame.minY - safeFrame.minY
        )
    }

    var body: some View {
        let fold = self.fold
        let controlHandle = ScreenDockLayout.handle + 2 * ScreenDockLayout.margin
        // Folded: what each half has to itself, and where the docks live.
        let displayRoom = fold.map { inSafeArea(ScreenFoldPanes.room(in: $0.display, safeArea: safeArea)) }
        let foldedAppPanes = fold.flatMap { fold -> ScreenAppDockLayout.FoldedPanes? in
            guard showsAppDock else { return nil }
            return ScreenAppDockLayout.foldedPanes(
                fold: fold,
                safeArea: safeArea,
                controlHandle: controlHandle,
                collapsed: appDockCollapsed
            )
        }
        let trackpad = foldedAppPanes.map { inSafeArea($0.trackpad) }
            ?? fold.map { inSafeArea(ScreenFoldPanes.room(in: $0.controls, safeArea: safeArea)) }
        let dockArea = foldedAppPanes.map { inSafeArea($0.controlDock) }
            ?? fold.map { inSafeArea($0.dockArea(safeArea: safeArea, handle: controlHandle)) }
        let appDockArea = foldedAppPanes.map { inSafeArea($0.appDock) }
        let controlDockBottomInset = fold == nil
            ? ScreenAppDockLayout.controlDockBottomInset(showsAppDock: showsAppDock, collapsed: appDockCollapsed)
            : 0
        ZStack {
            RemoteScreenSurface(
                renderer: session.renderer,
                videoView: session.videoView,
                input: session.input,
                videoSize: session.videoSize ?? CGSize(width: 16, height: 9),
                cursor: session.input.cursor,
                cursorVisible: session.input.cursorVisible,
                mode: session.input.mode,
                ownDisplay: session.virtualDisplay != nil,
                fold: fold,
                onViewportChange: session.viewportChanged
            )
            .background(Color(Palette.background))
            .modifier(ScreenFoldReader(reading: $foldReading, posture: $posture))
            .ignoresSafeArea()

            RemoteScreenKeyboard(
                mode: session.controlling ? (keyboardVisible ? .software : .hardware) : .inactive,
                input: session.input,
                onDone: { keyboardVisible = false }
            )
            .frame(width: 1, height: 1)
            .accessibilityHidden(true)

            if let failure = session.failure {
                VStack(spacing: 8) {
                    if let title = failure.title {
                        Text(title)
                            .font(Font(Fonts.ui(.sansMedium, 15)))
                            .foregroundStyle(Color(Palette.text))
                    }
                    Text(failure.detail)
                        .font(Font(Fonts.ui(.sans, 13)))
                        .foregroundStyle(failure.title == nil ? Color(Palette.warning) : Color(Palette.secondary))
                }
                .multilineTextAlignment(.center)
                .padding(.horizontal, 24)
                .screenPane(displayRoom)
            } else if session.choosingDisplay {
                // Folded, it is asked on the near half, where the taps are.
                ScreenDisplayPrompt(
                    deviceName: session.deviceName,
                    choices: session.displayChoices,
                    onChoose: { choice, remember in session.chooseDisplay(choice, remember: remember) },
                    onCancel: close
                )
                .screenPane(trackpad)
            } else if session.status != "Live" {
                Text(session.status)
                    .font(Font(Fonts.ui(.sans, 13)))
                    .foregroundStyle(Color(Palette.secondary))
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 24)
                    .screenPane(displayRoom)
            }
        }
        .overlay(alignment: .topLeading) {
            if let stats = session.streamStats {
                Circle()
                    .fill(stats.color)
                    .frame(width: 8, height: 8)
                    .padding(.top, 18)
                    .padding(.leading, 16)
                    .allowsHitTesting(false)
                    .accessibilityLabel(String(
                        format: "Connection %.0f frames per second",
                        stats.framesPerSecond
                    ))
            }
        }
        .overlay {
            if let trackpad, !trackpad.isEmpty, session.controlling, !session.choosingDisplay {
                ScreenTrackpadPane()
                    .screenPane(trackpad)
            }
        }
        .overlay(alignment: .bottom) {
            if showsAppDock, appDockArea == nil {
                appDock
            }
        }
        .overlay {
            if showsAppDock, let appDockArea {
                Color.clear
                    .allowsHitTesting(false)
                    .overlay(alignment: .bottom) {
                        appDock
                    }
                    .screenPane(appDockArea)
            }
        }
        .overlay {
            // The prompt is the whole screen's business and has its own way
            // out; the dock is there for everything after it.
            if !session.choosingDisplay {
                ScreenControlDock(
                    keyboardVisible: keyboardVisible,
                    controlling: session.controlling,
                    inputMode: session.input.mode,
                    displayMode: session.displayChoice,
                    displayModes: session.displayChoices,
                    display: mirroredDisplay,
                    rowWhenShort: fold != nil,
                    onClose: close,
                    onToggleKeyboard: { keyboardVisible.toggle() },
                    onToggleInputMode: { session.input.mode = session.input.mode.other },
                    onSelectDisplayMode: session.switchDisplayMode,
                    onNextDisplay: session.showNextDisplay
                )
                .padding(.bottom, controlDockBottomInset)
                .screenPane(dockArea)
            }
        }
        .modifier(ScreenSafeFrameReader(frame: $safeFrame))
        .modifier(ScreenVerticalBarDisabled())
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .onChange(of: session.controlling) { _, controlling in
            if !controlling { keyboardVisible = false }
        }
        .onChange(of: session.displayChoice) { _, choice in
            if choice != .appMode { appDockCollapsed = false }
        }
        .onAppear { session.viewerAppeared() }
        .onDisappear { session.viewerDisappeared() }
    }

    private var appDock: some View {
        ScreenAppDock(
            apps: session.runningApps,
            stagedAppPid: session.stagedAppPid,
            stagedAppName: session.stagedAppName,
            accessibilityGranted: session.appAccessibilityGranted,
            errorMessage: session.appModeError,
            isSwitchingApp: session.isSwitchingApp,
            switchingAppPid: session.switchingAppPid,
            collapsed: $appDockCollapsed,
            iconForApp: { session.appIcon(for: $0) },
            onSelectApp: { app, windowId in session.selectApp(app, windowId: windowId) },
            onDismissError: { session.dismissAppModeError() }
        )
    }

    private func close() {
        Task { await ScreenShareCenter.shared.end(session) }
    }
}

/// The fold's near half while it is a trackpad: it says so, and takes no
/// touches itself. They go through to the surface beneath, which handles them
/// like any others.
private struct ScreenTrackpadPane: View {
    var body: some View {
        RoundedRectangle(cornerRadius: 22, style: .continuous)
            .fill(.white.opacity(0.05))
            .overlay(
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .strokeBorder(.white.opacity(0.12), lineWidth: 0.5)
            )
            .overlay {
                Label("Trackpad", systemImage: "rectangle.and.hand.point.up.left")
                    .font(Font(Fonts.ui(.sans, 13)))
                    .foregroundStyle(.white.opacity(0.3))
            }
            .padding(8)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
    }
}

/// What iOS says about the fold where it crosses a view.
private struct ScreenFoldReading: Equatable, Sendable {
    /// The view, in global coordinates.
    var frame = CGRect.zero
    /// The fold, in the view's own.
    var divisions: [ScreenFoldDivision] = []
}

/// Reads the fold from the view it is on: the division reserved regions that
/// cross it, and the hinge's status. Both arrived with the iPhone Duo in iOS
/// 27.1; before that, and on a phone with no hinge, there is nothing to read
/// and the reading stays empty.
private struct ScreenFoldReader: ViewModifier {
    @Binding var reading: ScreenFoldReading
    @Binding var posture: ScreenFoldPosture

    func body(content: Content) -> some View {
        if #available(iOS 27.1, *) {
            content
                .onGeometryChange(for: ScreenFoldReading.self) { proxy in
                    ScreenFoldReading(
                        frame: proxy.frame(in: .global),
                        // Unmirrored: the surface is UIKit's, which doesn't flip.
                        divisions: proxy
                            .reservedRegions(kind: .division, layoutDirectionBehavior: .fixed)
                            .map { ScreenFoldDivision(frame: $0.frame, isActive: $0.isActive) }
                    )
                } action: { reading = $0 }
                .onHingeChange { _, context in
                    posture = ScreenFoldPosture(context.hinge)
                }
        } else {
            content
        }
    }
}

/// Where the safe area is, for the fold's layout. Not needed before iOS 27.1.
private struct ScreenSafeFrameReader: ViewModifier {
    @Binding var frame: CGRect

    func body(content: Content) -> some View {
        if #available(iOS 27.1, *) {
            content.onGeometryChange(for: CGRect.self) { proxy in
                proxy.frame(in: .global)
            } action: { frame = $0 }
        } else {
            content
        }
    }
}

/// Keeps SwiftUI in sync with `ScreenViewerHost.preferredVerticalBarBehavior`:
/// the viewer uses its own floating dock, not iPhone Duo's vertical bar.
private struct ScreenVerticalBarDisabled: ViewModifier {
    func body(content: Content) -> some View {
        if #available(iOS 27.1, *) {
            content.toolbarVerticalBehavior(.disabled)
        } else {
            content
        }
    }
}

@available(iOS 27.1, *)
private extension ScreenFoldPosture {
    /// Nil is a device with no hinge.
    init(_ hinge: DeviceHinge?) {
        guard let status = hinge?.status else {
            self = .unknown
            return
        }
        if status == .partiallyOpen {
            self = .partiallyOpen
        } else if status == .fullyOpen {
            self = .fullyOpen
        } else if status == .closed {
            self = .closed
        } else {
            self = .unknown
        }
    }
}

private extension View {
    /// Laid out in `rect` of its parent: one half of a folded viewer. With no
    /// rect it is left exactly as it was.
    @ViewBuilder
    func screenPane(_ rect: CGRect?) -> some View {
        if let rect {
            frame(width: rect.width, height: rect.height)
                .position(x: rect.midX, y: rect.midY)
        } else {
            self
        }
    }
}
