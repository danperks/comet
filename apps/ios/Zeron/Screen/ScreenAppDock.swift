// Floating iOS-style Liquid Glass app dock for Screen Share App Mode.
// Shows running Mac apps at the bottom of the viewer: tapping a single-window
// app stages it onto the virtual display immediately, while multi-window apps
// open a native Menu listing their windows.

import SwiftUI
import UIKit

/// Status / hint pill shown above `ScreenAppDock`, in priority order.
enum ScreenAppDockBanner: Equatable {
    case error(String)
    case accessibilityNeeded
    case tapHint

    static func resolve(
        error: String?,
        accessibilityGranted: Bool,
        stagedAppPid: Int32?,
        isSwitchingApp: Bool,
        hasApps: Bool,
        collapsed: Bool
    ) -> ScreenAppDockBanner? {
        if let error, !error.isEmpty {
            return .error(error)
        }
        if !accessibilityGranted {
            return .accessibilityNeeded
        }
        if !collapsed, stagedAppPid == nil, !isSwitchingApp, hasApps {
            return .tapHint
        }
        return nil
    }

    var text: String {
        switch self {
        case let .error(message): message
        case .accessibilityNeeded: "Enable Accessibility for Zeron on your Mac"
        case .tapHint: "Tap an app to share its window"
        }
    }
}

/// Formatting helpers for multi-window menus and fallback app tiles.
enum ScreenAppDockFormatting {
    static func windowMenuTitle(_ window: ScreenAppWindow, index: Int) -> String {
        let trimmed = window.title.trimmingCharacters(in: .whitespacesAndNewlines)
        let base = trimmed.isEmpty ? "Window \(index + 1)" : trimmed
        return window.minimized ? "\(base) · Minimized" : base
    }

    static func windowMenuSymbol(_ window: ScreenAppWindow) -> String? {
        if window.staged { return "checkmark" }
        if window.minimized { return "minus.square" }
        return nil
    }

    static func fallbackInitial(for name: String) -> String {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let first = trimmed.first else { return "?" }
        return String(first).uppercased()
    }
}

/// Non-overlapping layout math between `ScreenAppDock`, `ScreenControlDock`,
/// and the half-folded iPhone Duo trackpad layout.
enum ScreenAppDockLayout {
    static let iconSize: CGFloat = 44
    static let iconCornerRadius: CGFloat = 10
    static let dockCornerRadius: CGFloat = 24
    static let expandedHeight: CGFloat = 76
    static let collapsedHeight: CGFloat = 44
    static let clearanceGap: CGFloat = 6
    static let minimumTrackpadBand: CGFloat = 80

    struct FoldedPanes: Equatable {
        var trackpad: CGRect
        var controlDock: CGRect
        var appDock: CGRect
    }

    /// Bottom inset reserved above `ScreenAppDock` so `ScreenControlDock`
    /// never overlaps it on full-screen (unfolded) layouts.
    static func controlDockBottomInset(showsAppDock: Bool, collapsed: Bool) -> CGFloat {
        guard showsAppDock else { return 0 }
        return (collapsed ? collapsedHeight : expandedHeight) + clearanceGap
    }

    /// Splits a half-folded Duo's panes so the trackpad, `ScreenControlDock`,
    /// and `ScreenAppDock` never overlap — with or without the keyboard up.
    static func foldedPanes(
        fold: ScreenFoldPanes,
        safeArea: CGRect,
        controlHandle: CGFloat,
        collapsed: Bool
    ) -> FoldedPanes {
        let displayRoom = ScreenFoldPanes.room(in: fold.display, safeArea: safeArea)
        let controlsRoom = ScreenFoldPanes.room(in: fold.controls, safeArea: safeArea)
        let dockHeight = collapsed ? collapsedHeight : expandedHeight
        let minUpper = max(controlHandle, minimumTrackpadBand)

        if controlsRoom.height >= minUpper + dockHeight + clearanceGap {
            let upperHeight = controlsRoom.height - dockHeight - clearanceGap
            let upper = CGRect(
                x: controlsRoom.minX,
                y: controlsRoom.minY,
                width: controlsRoom.width,
                height: upperHeight
            )
            let appDock = CGRect(
                x: controlsRoom.minX,
                y: controlsRoom.maxY - dockHeight,
                width: controlsRoom.width,
                height: dockHeight
            )
            return FoldedPanes(trackpad: upper, controlDock: upper, appDock: appDock)
        }

        // Keyboard left too little room on the trackpad half: place the app
        // dock along the bottom of the display half and keep the control dock
        // strictly clear of it.
        let clampedDockHeight = min(dockHeight, displayRoom.height)
        let appDock = CGRect(
            x: displayRoom.minX,
            y: displayRoom.maxY - clampedDockHeight,
            width: displayRoom.width,
            height: clampedDockHeight
        )
        var controlDock = fold.dockArea(safeArea: safeArea, handle: controlHandle)
        if controlDock.intersects(appDock) {
            let trimmedHeight = max(0, appDock.minY - clearanceGap - controlDock.minY)
            controlDock = CGRect(
                x: controlDock.minX,
                y: controlDock.minY,
                width: controlDock.width,
                height: trimmedHeight
            )
        }
        return FoldedPanes(trackpad: controlsRoom, controlDock: controlDock, appDock: appDock)
    }
}

struct ScreenAppDock: View {
    var apps: [ScreenApp]
    var stagedAppPid: Int32?
    var stagedAppName: String?
    var accessibilityGranted: Bool
    var errorMessage: String?
    var isSwitchingApp: Bool
    var switchingAppPid: Int32?
    @Binding var collapsed: Bool
    var iconForApp: (ScreenApp) -> UIImage?
    var onSelectApp: (ScreenApp, UInt32?) -> Void
    var onDismissError: () -> Void = {}

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var spring: Animation? {
        reduceMotion ? nil : .spring(duration: 0.28, bounce: 0.15)
    }

    private var banner: ScreenAppDockBanner? {
        ScreenAppDockBanner.resolve(
            error: errorMessage,
            accessibilityGranted: accessibilityGranted,
            stagedAppPid: stagedAppPid,
            isSwitchingApp: isSwitchingApp,
            hasApps: !apps.isEmpty,
            collapsed: collapsed
        )
    }

    var body: some View {
        VStack(spacing: 8) {
            if let banner {
                bannerPill(banner)
                    .transition(.opacity.combined(with: .move(edge: .bottom)))
            }

            if collapsed {
                collapsedPill
                    .transition(.scale(scale: 0.88).combined(with: .opacity))
            } else {
                expandedDock
                    .transition(.scale(scale: 0.94).combined(with: .opacity))
            }
        }
        .padding(.horizontal, 14)
        .padding(.bottom, 8)
        .environment(\.colorScheme, .dark)
        .animation(spring, value: collapsed)
        .animation(spring, value: banner)
        .animation(spring, value: stagedAppPid)
    }

    // MARK: Banner pill

    @ViewBuilder
    private func bannerPill(_ banner: ScreenAppDockBanner) -> some View {
        let content = HStack(spacing: 6) {
            switch banner {
            case .error:
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Color(Palette.warning))
            case .accessibilityNeeded:
                Image(systemName: "hand.raised.fill")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.orange)
            case .tapHint:
                Image(systemName: "hand.tap")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(.white.opacity(0.75))
            }

            Text(banner.text)
                .font(Font(Fonts.ui(.sansMedium, 12)))
                .foregroundStyle(.white.opacity(banner == .tapHint ? 0.85 : 0.96))
                .lineLimit(2)
                .multilineTextAlignment(.center)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .background(.ultraThinMaterial, in: Capsule())
        .overlay(
            Capsule().strokeBorder(
                bannerStroke(for: banner),
                lineWidth: 0.5
            )
        )
        .shadow(color: .black.opacity(0.28), radius: 10, y: 3)

        if case .error = banner {
            Button(action: onDismissError) {
                content
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("screen-app-dock-error")
        } else {
            content
                .allowsHitTesting(false)
                .accessibilityIdentifier(
                    banner == .accessibilityNeeded
                        ? "screen-app-dock-accessibility"
                        : "screen-app-dock-hint"
                )
        }
    }

    private func bannerStroke(for banner: ScreenAppDockBanner) -> Color {
        switch banner {
        case .error: Color(Palette.warning).opacity(0.45)
        case .accessibilityNeeded: Color.orange.opacity(0.45)
        case .tapHint: Color.white.opacity(0.14)
        }
    }

    // MARK: Collapsed pill

    private var collapsedPill: some View {
        Button {
            withAnimation(spring) { collapsed = false }
        } label: {
            HStack(spacing: 7) {
                if isSwitchingApp {
                    ProgressView()
                        .controlSize(.mini)
                        .tint(.white)
                } else {
                    Image(systemName: "dock.rectangle")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(.white.opacity(0.9))
                }
                Text(stagedAppName ?? "Apps")
                    .font(Font(Fonts.ui(.sansMedium, 13)))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                Image(systemName: "chevron.up")
                    .font(.system(size: 11, weight: .bold))
                    .foregroundStyle(.white.opacity(0.7))
            }
            .padding(.horizontal, 14)
            .frame(height: 36)
            .background(.ultraThinMaterial, in: Capsule())
            .overlay(Capsule().strokeBorder(.white.opacity(0.14), lineWidth: 0.5))
            .shadow(color: .black.opacity(0.35), radius: 12, y: 4)
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Show App Dock")
        .accessibilityIdentifier("screen-app-dock-expand")
    }

    // MARK: Expanded dock

    private var expandedDock: some View {
        let shape = RoundedRectangle(cornerRadius: ScreenAppDockLayout.dockCornerRadius, style: .continuous)
        return HStack(spacing: 0) {
            if apps.isEmpty {
                emptyDockContent
            } else {
                let iconRow = HStack(spacing: 10) {
                    ForEach(apps) { app in
                        appSlot(app)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.top, 10)
                .padding(.bottom, 8)

                ViewThatFits(in: .horizontal) {
                    iconRow
                    ScrollView(.horizontal) {
                        iconRow
                    }
                    .scrollIndicators(.hidden)
                    .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
                }
            }

            Rectangle()
                .fill(.white.opacity(0.14))
                .frame(width: 0.5, height: 32)
                .padding(.trailing, 4)

            Button {
                withAnimation(spring) { collapsed = true }
            } label: {
                Group {
                    if isSwitchingApp && switchingAppPid == nil {
                        ProgressView()
                            .controlSize(.small)
                            .tint(.white)
                    } else {
                        Image(systemName: "chevron.down")
                            .font(.system(size: 13, weight: .bold))
                            .foregroundStyle(.white.opacity(0.8))
                    }
                }
                .frame(width: 34, height: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .padding(.trailing, 6)
            .accessibilityLabel("Hide App Dock")
            .accessibilityIdentifier("screen-app-dock-collapse")
        }
        .fixedSize(horizontal: false, vertical: true)
        .background(.ultraThinMaterial, in: shape)
        .overlay(shape.strokeBorder(.white.opacity(0.14), lineWidth: 0.5))
        .shadow(color: .black.opacity(0.38), radius: 18, y: 6)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("screen-app-dock")
    }

    private var emptyDockContent: some View {
        HStack(spacing: 8) {
            ProgressView()
                .controlSize(.small)
                .tint(.white.opacity(0.8))
            Text("Loading apps…")
                .font(Font(Fonts.ui(.sans, 13)))
                .foregroundStyle(.white.opacity(0.75))
        }
        .padding(.horizontal, 16)
        .frame(height: 68)
    }

    // MARK: App icon slot

    @ViewBuilder
    private func appSlot(_ app: ScreenApp) -> some View {
        let isStaged = app.pid == stagedAppPid
        let isLoading = isSwitchingApp && switchingAppPid == app.pid

        if app.windows.count > 1 {
            Menu {
                Section(app.name) {
                    ForEach(Array(app.windows.enumerated()), id: \.element.windowId) { index, window in
                        Button {
                            onSelectApp(app, window.windowId)
                        } label: {
                            let title = ScreenAppDockFormatting.windowMenuTitle(window, index: index)
                            if let symbol = ScreenAppDockFormatting.windowMenuSymbol(window) {
                                Label(title, systemImage: symbol)
                            } else {
                                Text(title)
                            }
                        }
                    }
                }
            } label: {
                appIconColumn(app: app, isStaged: isStaged, isLoading: isLoading)
            }
            .accessibilityLabel("\(app.name), \(app.windows.count) windows")
            .accessibilityHint("Choose a window to share.")
            .accessibilityAddTraits(isStaged ? .isSelected : [])
            .accessibilityIdentifier("screen-app-icon-\(app.pid)")
        } else {
            Button {
                onSelectApp(app, app.windows.first?.windowId)
            } label: {
                appIconColumn(app: app, isStaged: isStaged, isLoading: isLoading)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(app.name)
            .accessibilityHint(isStaged ? "Currently shared." : "Shares this app's window.")
            .accessibilityAddTraits(isStaged ? .isSelected : [])
            .accessibilityIdentifier("screen-app-icon-\(app.pid)")
        }
    }

    private func appIconColumn(app: ScreenApp, isStaged: Bool, isLoading: Bool) -> some View {
        let shape = RoundedRectangle(cornerRadius: ScreenAppDockLayout.iconCornerRadius, style: .continuous)
        return VStack(spacing: 4) {
            ZStack {
                if let image = iconForApp(app) {
                    Image(uiImage: image)
                        .resizable()
                        .interpolation(.high)
                        .scaledToFill()
                } else {
                    fallbackTile(for: app)
                }

                if isLoading {
                    shape.fill(.black.opacity(0.45))
                    ProgressView()
                        .controlSize(.small)
                        .tint(.white)
                }
            }
            .frame(width: ScreenAppDockLayout.iconSize, height: ScreenAppDockLayout.iconSize)
            .clipShape(shape)
            .overlay(
                shape.strokeBorder(
                    isStaged ? Color.white.opacity(0.92) : Color.white.opacity(0.12),
                    lineWidth: isStaged ? 2 : 0.5
                )
            )
            .shadow(
                color: isStaged ? .white.opacity(0.28) : .black.opacity(0.25),
                radius: isStaged ? 6 : 3,
                y: 1
            )

            Circle()
                .fill(isStaged ? Color.white : Color.clear)
                .frame(width: 4, height: 4)
        }
        .contentShape(Rectangle())
    }

    private func fallbackTile(for app: ScreenApp) -> some View {
        let palette: [Color] = [
            Color(red: 0.25, green: 0.48, blue: 0.92),
            Color(red: 0.52, green: 0.36, blue: 0.88),
            Color(red: 0.18, green: 0.64, blue: 0.56),
            Color(red: 0.86, green: 0.44, blue: 0.28),
            Color(red: 0.78, green: 0.30, blue: 0.54),
            Color(red: 0.34, green: 0.56, blue: 0.78),
        ]
        let hash = app.iconCacheKey.unicodeScalars.reduce(0) { ($0 &* 31) &+ Int($1.value) }
        let base = palette[abs(hash) % palette.count]
        return ZStack {
            LinearGradient(
                colors: [base.opacity(0.95), base.opacity(0.72)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            Text(ScreenAppDockFormatting.fallbackInitial(for: app.name))
                .font(.system(size: 20, weight: .semibold, design: .rounded))
                .foregroundStyle(.white)
        }
    }
}
