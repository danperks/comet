import XCTest
@testable import Zeron

final class ScreenAppModeTests: XCTestCase {
    /// Minimal valid 1x1 transparent PNG encoded as base64.
    private let validPngBase64 =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="

    // MARK: Icon cache

    @MainActor
    func testIconCacheDecodesOncePerKeyAndPayload() {
        let cache = ScreenAppIconCache()
        let safari = ScreenApp(
            pid: 101,
            bundleId: "com.apple.Safari",
            name: "Safari",
            active: true,
            iconPng: validPngBase64,
            windows: []
        )
        let first = cache.image(for: safari)
        XCTAssertNotNil(first)
        XCTAssertEqual(cache.decodeCount, 1)

        // Repeated reads and refresh warms with the same payload never re-decode.
        let second = cache.image(for: safari)
        XCTAssertTrue(first === second)
        cache.warm(apps: [safari])
        XCTAssertEqual(cache.decodeCount, 1)

        // A later refresh omitting iconPng keeps the cached UIImage by bundleId.
        let safariWithoutIcon = ScreenApp(
            pid: 202,
            bundleId: "com.apple.Safari",
            name: "Safari",
            active: false,
            iconPng: nil,
            windows: []
        )
        XCTAssertTrue(cache.image(for: safariWithoutIcon) === first)
        XCTAssertEqual(cache.decodeCount, 1)

        // Apps without a bundleId key by pid.
        let cli = ScreenApp(
            pid: 303,
            bundleId: nil,
            name: "Tool",
            active: false,
            iconPng: validPngBase64,
            windows: []
        )
        XCTAssertNotNil(cache.image(for: cli))
        XCTAssertEqual(cache.decodeCount, 2)

        // Invalid base64 fails safely.
        let bad = ScreenApp(
            pid: 404,
            bundleId: "com.example.bad",
            name: "Bad",
            active: false,
            iconPng: "%%%not-base64%%%",
            windows: []
        )
        XCTAssertNil(cache.image(for: bad))
        XCTAssertEqual(cache.decodeCount, 2)
    }

    // MARK: Banner priority & formatting

    func testBannerPriorityAndCopy() {
        let err = ScreenAppDockBanner.resolve(
            error: "Accessibility required",
            accessibilityGranted: false,
            stagedAppPid: nil,
            isSwitchingApp: false,
            hasApps: true,
            collapsed: false
        )
        XCTAssertEqual(err, .error("Accessibility required"))
        XCTAssertEqual(err?.text, "Accessibility required")

        let ax = ScreenAppDockBanner.resolve(
            error: nil,
            accessibilityGranted: false,
            stagedAppPid: nil,
            isSwitchingApp: false,
            hasApps: true,
            collapsed: false
        )
        XCTAssertEqual(ax, .accessibilityNeeded)
        XCTAssertEqual(ax?.text, "Enable Accessibility for Zeron on your Mac")

        let hint = ScreenAppDockBanner.resolve(
            error: nil,
            accessibilityGranted: true,
            stagedAppPid: nil,
            isSwitchingApp: false,
            hasApps: true,
            collapsed: false
        )
        XCTAssertEqual(hint, .tapHint)
        XCTAssertEqual(hint?.text, "Tap an app to share its window")

        // Suppressed once staged, while switching, when empty, or when collapsed.
        XCTAssertNil(ScreenAppDockBanner.resolve(
            error: nil, accessibilityGranted: true, stagedAppPid: 42,
            isSwitchingApp: false, hasApps: true, collapsed: false
        ))
        XCTAssertNil(ScreenAppDockBanner.resolve(
            error: nil, accessibilityGranted: true, stagedAppPid: nil,
            isSwitchingApp: true, hasApps: true, collapsed: false
        ))
        XCTAssertNil(ScreenAppDockBanner.resolve(
            error: nil, accessibilityGranted: true, stagedAppPid: nil,
            isSwitchingApp: false, hasApps: false, collapsed: false
        ))
        XCTAssertNil(ScreenAppDockBanner.resolve(
            error: nil, accessibilityGranted: true, stagedAppPid: nil,
            isSwitchingApp: false, hasApps: true, collapsed: true
        ))
    }

    func testWindowMenuAndFallbackFormatting() {
        let staged = ScreenAppWindow(windowId: 1, title: "Inbox", width: 800, height: 600, minimized: false, staged: true)
        XCTAssertEqual(ScreenAppDockFormatting.windowMenuTitle(staged, index: 0), "Inbox")
        XCTAssertEqual(ScreenAppDockFormatting.windowMenuSymbol(staged), "checkmark")

        let minimized = ScreenAppWindow(windowId: 2, title: "   ", width: 800, height: 600, minimized: true, staged: false)
        XCTAssertEqual(ScreenAppDockFormatting.windowMenuTitle(minimized, index: 1), "Window 2 · Minimized")
        XCTAssertEqual(ScreenAppDockFormatting.windowMenuSymbol(minimized), "minus.square")

        let normal = ScreenAppWindow(windowId: 3, title: "Notes", width: 800, height: 600, minimized: false, staged: false)
        XCTAssertEqual(ScreenAppDockFormatting.windowMenuTitle(normal, index: 2), "Notes")
        XCTAssertNil(ScreenAppDockFormatting.windowMenuSymbol(normal))

        XCTAssertEqual(ScreenAppDockFormatting.fallbackInitial(for: "slack"), "S")
        XCTAssertEqual(ScreenAppDockFormatting.fallbackInitial(for: "   "), "?")
    }

    // MARK: Dock layout coordination (unfolded + Duo fold)

    func testUnfoldedControlDockInsetReservesSpaceForAppDock() {
        XCTAssertEqual(ScreenAppDockLayout.controlDockBottomInset(showsAppDock: false, collapsed: false), 0)
        XCTAssertEqual(
            ScreenAppDockLayout.controlDockBottomInset(showsAppDock: true, collapsed: false),
            ScreenAppDockLayout.expandedHeight + ScreenAppDockLayout.clearanceGap
        )
        XCTAssertEqual(
            ScreenAppDockLayout.controlDockBottomInset(showsAppDock: true, collapsed: true),
            ScreenAppDockLayout.collapsedHeight + ScreenAppDockLayout.clearanceGap
        )
    }

    func testFoldedDuoPanesNeverOverlapAppDockTrackpadOrControlDock() throws {
        let laptop = CGSize(width: 669, height: 951)
        let foldRect = CGRect(x: 0, y: 465, width: 669, height: 21)
        let panes = try XCTUnwrap(ScreenFoldLayout.panes(
            in: laptop,
            divisions: [ScreenFoldDivision(frame: foldRect, isActive: true)],
            posture: .partiallyOpen
        ))
        let handle = ScreenDockLayout.handle + 2 * ScreenDockLayout.margin

        // 1. No keyboard: app dock takes bottom strip of controls half; trackpad & control dock stay above it.
        let safeArea = CGRect(x: 0, y: 24, width: 669, height: 951 - 24 - 21)
        for collapsed in [false, true] {
            let layout = ScreenAppDockLayout.foldedPanes(
                fold: panes, safeArea: safeArea, controlHandle: handle, collapsed: collapsed
            )
            XCTAssertFalse(layout.appDock.intersects(layout.trackpad))
            XCTAssertFalse(layout.appDock.intersects(layout.controlDock))
            XCTAssertFalse(layout.appDock.intersects(panes.display))
            XCTAssertGreaterThanOrEqual(layout.appDock.minY, panes.controls.minY)
            XCTAssertLessThanOrEqual(layout.trackpad.maxY + ScreenAppDockLayout.clearanceGap, layout.appDock.minY + 0.001)
        }

        // 2. Keyboard up (113pt trackpad strip): expanded app dock moves to display bottom, clear of trackpad & control dock.
        let withKeyboard = CGRect(x: 0, y: 24, width: 669, height: 951 - 24 - 352)
        let keyboardLayout = ScreenAppDockLayout.foldedPanes(
            fold: panes, safeArea: withKeyboard, controlHandle: handle, collapsed: false
        )
        XCTAssertFalse(keyboardLayout.appDock.intersects(keyboardLayout.trackpad))
        XCTAssertFalse(keyboardLayout.appDock.intersects(keyboardLayout.controlDock))
        XCTAssertTrue(panes.display.contains(keyboardLayout.appDock))

        // 3. Full-height keyboard covering controls: both docks live in display half, strictly disjoint.
        let covered = CGRect(x: 0, y: 24, width: 669, height: 951 - 24 - 460)
        let coveredLayout = ScreenAppDockLayout.foldedPanes(
            fold: panes, safeArea: covered, controlHandle: handle, collapsed: false
        )
        XCTAssertFalse(coveredLayout.appDock.intersects(coveredLayout.controlDock))
        XCTAssertLessThanOrEqual(
            coveredLayout.controlDock.maxY + ScreenAppDockLayout.clearanceGap,
            coveredLayout.appDock.minY + 0.001
        )
    }
}
