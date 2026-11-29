import XCTest
@testable import Zeron

final class ScreenDisplayChoiceTests: XCTestCase {
    private var defaults: UserDefaults!
    private let suite = "ScreenDisplayChoiceTests"

    override func setUp() {
        super.setUp()
        defaults = UserDefaults(suiteName: suite)
        defaults.removePersistentDomain(forName: suite)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        super.tearDown()
    }

    private func listed(_ json: String) throws -> ListDisplaysResult {
        try JSONDecoder().decode(ListDisplaysResult.self, from: Data(json.utf8))
    }

    private let monitor = #"{"id":3,"width":3440,"height":1440,"isDefault":true}"#
    private let shareMade = #"{"id":70,"width":640,"height":1244,"isDefault":false,"isVirtual":true}"#
    private let granted = #"{"supported":true,"permission":"granted","canShare":true,"displayCount":1}"#
    private let headless = #"{"supported":true,"permission":"granted","canShare":false,"displayCount":0}"#

    func testAHostWithAMonitorThatCanMakeDisplaysAsks() throws {
        let host = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted),"virtualDisplays":true}"#)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: host, remembered: nil, canAsk: true), .ask)
    }

    func testARememberedChoiceIsUsedWithoutAsking() throws {
        let host = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted),"virtualDisplays":true}"#)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: host, remembered: .newDisplay, canAsk: true), .use(.newDisplay))
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: host, remembered: .mirror, canAsk: true), .use(.mirror))
    }

    func testAFittedMirrorIsOfferedOnlyWhereTheHostCanDoIt() throws {
        let fitted = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted),"virtualDisplays":true,"fittedMirror":true}"#)
        XCTAssertEqual(ScreenDisplayPlan.choices(for: fitted), [.mirror, .mirrorFitted, .newDisplay])
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: fitted, remembered: nil, canAsk: true), .ask)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: fitted, remembered: .mirrorFitted, canAsk: true), .use(.mirrorFitted))

        // A host from before fitted mirrors, or one that says it can't.
        let older = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted),"virtualDisplays":true}"#)
        XCTAssertNil(older.fittedMirror)
        XCTAssertEqual(ScreenDisplayPlan.choices(for: older), [.mirror, .newDisplay])
        let unable = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted),"virtualDisplays":true,"fittedMirror":false}"#)
        XCTAssertEqual(ScreenDisplayPlan.choices(for: unable), [.mirror, .newDisplay])
        // Remembered where it worked, on a host that can no longer do it: ask.
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: older, remembered: .mirrorFitted, canAsk: true), .ask)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: unable, remembered: .mirrorFitted, canAsk: false), .use(.mirror))
    }

    func testAHeadlessOrDisplaylessHostNeverAsksAboutAFittedMirror() throws {
        let none = try listed(#"{"displays":[],"capability":\#(headless),"virtualDisplays":true,"fittedMirror":false}"#)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: none, remembered: .mirrorFitted, canAsk: true), .use(.newDisplay))
        let old = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted)}"#)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: old, remembered: .mirrorFitted, canAsk: true), .use(.mirror))
    }

    func testWithNowhereToAskTheShareMirrors() throws {
        let host = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted),"virtualDisplays":true}"#)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: host, remembered: nil, canAsk: false), .use(.mirror))
    }

    func testAHeadlessHostGetsANewDisplayWithoutAsking() throws {
        let none = try listed(#"{"displays":[],"capability":\#(headless),"virtualDisplays":true}"#)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: none, remembered: nil, canAsk: true), .use(.newDisplay))
        // Nothing to mirror, whatever was remembered when it had a monitor.
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: none, remembered: .mirror, canAsk: true), .use(.newDisplay))

        // A display left by a share is not a monitor.
        let onlyShareMade = try listed(#"{"displays":[\#(shareMade)],"capability":\#(granted),"virtualDisplays":true}"#)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: onlyShareMade, remembered: nil, canAsk: true), .use(.newDisplay))
    }

    func testAHostThatCannotMakeDisplaysMirrorsWithoutAsking() throws {
        // An engine from before virtual displays: no such field.
        let old = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted)}"#)
        XCTAssertNil(old.virtualDisplays)
        XCTAssertNil(old.displays[0].isVirtual)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: old, remembered: nil, canAsk: true), .use(.mirror))
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: old, remembered: .newDisplay, canAsk: true), .use(.mirror))

        let unsupported = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted),"virtualDisplays":false}"#)
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: unsupported, remembered: .newDisplay, canAsk: true), .use(.mirror))

        // The list never arrived.
        XCTAssertEqual(ScreenDisplayPlan.plan(listed: nil, remembered: .newDisplay, canAsk: true), .use(.mirror))
    }

    func testChoicesAreRememberedPerDeviceAndReset() {
        XCTAssertNil(ScreenDisplayPreferences.choice(for: "mac-1", in: defaults))
        XCTAssertEqual(ScreenDisplayPreferences.count(in: defaults), 0)

        ScreenDisplayPreferences.remember(.newDisplay, for: "mac-1", in: defaults)
        ScreenDisplayPreferences.remember(.mirror, for: "mac-2", in: defaults)
        XCTAssertEqual(ScreenDisplayPreferences.choice(for: "mac-1", in: defaults), .newDisplay)
        XCTAssertEqual(ScreenDisplayPreferences.choice(for: "mac-2", in: defaults), .mirror)
        XCTAssertNil(ScreenDisplayPreferences.choice(for: "mac-3", in: defaults))
        XCTAssertEqual(ScreenDisplayPreferences.count(in: defaults), 2)

        ScreenDisplayPreferences.remember(.mirror, for: "mac-1", in: defaults)
        XCTAssertEqual(ScreenDisplayPreferences.choice(for: "mac-1", in: defaults), .mirror)
        XCTAssertEqual(ScreenDisplayPreferences.count(in: defaults), 2)

        ScreenDisplayPreferences.remember(.mirrorFitted, for: "mac-3", in: defaults)
        XCTAssertEqual(ScreenDisplayPreferences.choice(for: "mac-3", in: defaults), .mirrorFitted)
        XCTAssertEqual(
            defaults.dictionary(forKey: "screenShare.displayChoices")?["mac-3"] as? String,
            "mirrorFitted",
            "the same string the desktop stores"
        )

        ScreenDisplayPreferences.reset(in: defaults)
        XCTAssertNil(ScreenDisplayPreferences.choice(for: "mac-1", in: defaults))
        XCTAssertEqual(ScreenDisplayPreferences.count(in: defaults), 0)
    }

    func testAStartSaysWhetherTheShareHasItsOwnDisplay() throws {
        let offer = #"{"type":"offer","sdp":"v=0"}"#
        let mirrored = try JSONDecoder().decode(ScreenStart.self, from: Data(
            #"{"sessionId":"s","role":"share","offer":\#(offer)}"#.utf8
        ))
        XCTAssertNil(mirrored.virtualDisplay)

        let own = try JSONDecoder().decode(ScreenStart.self, from: Data(
            #"{"sessionId":"s","role":"share","offer":\#(offer),"virtualDisplay":{"width":640,"height":1244,"scale":2}}"#.utf8
        ))
        XCTAssertEqual(own.virtualDisplay, ScreenVirtualDisplay(width: 640, height: 1244, scale: 2))
        XCTAssertNil(own.fittedMirror)

        let fitted = try JSONDecoder().decode(ScreenStart.self, from: Data(
            #"{"sessionId":"s","role":"share","offer":\#(offer),"virtualDisplay":{"width":640,"height":1244,"scale":2},"fittedMirror":true}"#.utf8
        ))
        XCTAssertEqual(fitted.fittedMirror, true)
    }

    func testTheViewportIsSentInWholePoints() {
        XCTAssertEqual(ScreenViewport.wire(CGSize(width: 401.6, height: 780.5)), CGSize(width: 402, height: 781))
        XCTAssertNil(ScreenViewport.wire(CGSize(width: 0.2, height: 300)))
        XCTAssertNil(ScreenViewport.wire(.zero))

        let params = ScreenSignalling.viewportParams(CGSize(width: 402, height: 781))
        XCTAssertEqual(params["width"] as? Int, 402)
        XCTAssertEqual(params["height"] as? Int, 781)
    }

    func testChoicesReflectWhatTheHostCanActuallyDo() throws {
        // No virtual displays or unknown host: mirror only.
        let legacy = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted)}"#)
        XCTAssertEqual(ScreenDisplayPlan.choices(for: legacy), [.mirror])
        let unsupported = try listed(#"{"displays":[\#(monitor)],"capability":\#(granted),"virtualDisplays":false}"#)
        XCTAssertEqual(ScreenDisplayPlan.choices(for: unsupported), [.mirror])
        XCTAssertEqual(ScreenDisplayPlan.choices(for: nil), [.mirror])

        // Headless or virtual-only host: new display only.
        let none = try listed(#"{"displays":[],"capability":\#(headless),"virtualDisplays":true,"fittedMirror":true}"#)
        XCTAssertEqual(ScreenDisplayPlan.choices(for: none), [.newDisplay])
        let onlyVirtual = try listed(#"{"displays":[\#(shareMade)],"capability":\#(granted),"virtualDisplays":true}"#)
        XCTAssertEqual(ScreenDisplayPlan.choices(for: onlyVirtual), [.newDisplay])
    }

    @MainActor
    func testCanSwitchDisplayModeGuards() {
        let all: [ScreenDisplayChoice] = [.mirror, .mirrorFitted, .newDisplay]
        XCTAssertTrue(ScreenShareSession.canSwitchDisplayMode(to: .newDisplay, from: .mirror, available: all, preview: false))
        XCTAssertTrue(ScreenShareSession.canSwitchDisplayMode(to: .mirrorFitted, from: .newDisplay, available: all, preview: false))
        XCTAssertTrue(ScreenShareSession.canSwitchDisplayMode(to: .mirror, from: .mirrorFitted, available: all, preview: false))

        // Same mode is a no-op.
        XCTAssertFalse(ScreenShareSession.canSwitchDisplayMode(to: .mirror, from: .mirror, available: all, preview: false))
        // Preview never switches.
        XCTAssertFalse(ScreenShareSession.canSwitchDisplayMode(to: .newDisplay, from: .mirror, available: all, preview: true))
        // Unavailable mode is rejected.
        XCTAssertFalse(ScreenShareSession.canSwitchDisplayMode(to: .mirrorFitted, from: .mirror, available: [.mirror, .newDisplay], preview: false))
        XCTAssertFalse(ScreenShareSession.canSwitchDisplayMode(to: .newDisplay, from: .mirror, available: [.mirror], preview: false))
        XCTAssertFalse(ScreenShareSession.canSwitchDisplayMode(to: .newDisplay, from: nil, available: [], preview: false))
    }

    func testDisplayChoiceLabelsAndSymbols() {
        XCTAssertEqual(ScreenDisplayChoice.mirror.title, "Mirror")
        XCTAssertEqual(ScreenDisplayChoice.mirrorFitted.title, "Mirror to fit")
        XCTAssertEqual(ScreenDisplayChoice.newDisplay.title, "New display")
        let symbols = ScreenDisplayChoice.allCases.map(\.symbolName)
        XCTAssertEqual(Set(symbols).count, ScreenDisplayChoice.allCases.count)
        XCTAssertTrue(symbols.allSatisfy { !$0.isEmpty })
    }
}
