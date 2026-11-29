import XCTest
@testable import Zeron

final class ScreenControlDockTests: XCTestCase {
    private var defaults: UserDefaults!
    private let suite = "ScreenControlDockTests"
    /// A phone's safe area, portrait.
    private let portrait = CGSize(width: 402, height: 781)

    override func setUp() {
        super.setUp()
        defaults = UserDefaults(suiteName: suite)
        defaults.removePersistentDomain(forName: suite)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        super.tearDown()
    }

    private func layout(_ edge: ScreenDockEdge, _ fraction: CGFloat, in size: CGSize? = nil, buttons: Int = 3) -> ScreenDockLayout {
        ScreenDockLayout(
            container: size ?? portrait,
            placement: ScreenDockPlacement(edge: edge, fraction: fraction),
            buttons: buttons
        )
    }

    func testAHandleDroppedAnywhereSnapsToTheNearestEdge() {
        XCTAssertEqual(
            ScreenDockPlacement.nearest(to: CGPoint(x: 60, y: 390.5), in: portrait),
            ScreenDockPlacement(edge: .left, fraction: 0.5)
        )
        XCTAssertEqual(ScreenDockPlacement.nearest(to: CGPoint(x: 350, y: 200), in: portrait).edge, .right)
        XCTAssertEqual(ScreenDockPlacement.nearest(to: CGPoint(x: 201, y: 40), in: portrait).edge, .top)

        let bottom = ScreenDockPlacement.nearest(to: CGPoint(x: 100.5, y: 760), in: portrait)
        XCTAssertEqual(bottom.edge, .bottom)
        XCTAssertEqual(bottom.fraction, 0.25, accuracy: 0.001)

        // Past the edge is still that edge, and stays on it.
        let thrown = ScreenDockPlacement.nearest(to: CGPoint(x: 900, y: -50), in: portrait)
        XCTAssertEqual(thrown, ScreenDockPlacement(edge: .right, fraction: 0))
    }

    func testTheHandleStaysInsideTheSafeAreaOnEveryEdge() {
        let inset = ScreenDockLayout.margin + ScreenDockLayout.handle / 2
        for edge in ScreenDockEdge.allCases {
            for fraction in [0, 0.5, 1] as [CGFloat] {
                let center = layout(edge, fraction).handleCenter
                XCTAssertGreaterThanOrEqual(center.x, inset, "\(edge) \(fraction)")
                XCTAssertLessThanOrEqual(center.x, portrait.width - inset, "\(edge) \(fraction)")
                XCTAssertGreaterThanOrEqual(center.y, inset, "\(edge) \(fraction)")
                XCTAssertLessThanOrEqual(center.y, portrait.height - inset, "\(edge) \(fraction)")
            }
        }
        XCTAssertEqual(layout(.left, 0.5).handleCenter, CGPoint(x: inset, y: 390.5))
        XCTAssertEqual(layout(.bottom, 0.5).handleCenter, CGPoint(x: 201, y: portrait.height - inset))
    }

    func testButtonsStackAlongTheEdgeAndComeOutAwayFromIt() {
        let reach = ScreenDockLayout.margin + ScreenDockLayout.handle

        let left = layout(.left, 0.5)
        XCTAssertGreaterThan(left.panelSize.height, left.panelSize.width, "a column on a side edge")
        XCTAssertGreaterThanOrEqual(left.panelCenter.x - left.panelSize.width / 2, reach)
        XCTAssertEqual(left.panelCenter.y, left.handleCenter.y)

        let right = layout(.right, 0.5)
        XCTAssertGreaterThan(right.panelSize.height, right.panelSize.width)
        XCTAssertLessThanOrEqual(right.panelCenter.x + right.panelSize.width / 2, portrait.width - reach)

        let top = layout(.top, 0.5)
        XCTAssertGreaterThan(top.panelSize.width, top.panelSize.height, "a row on the top and bottom")
        XCTAssertGreaterThanOrEqual(top.panelCenter.y - top.panelSize.height / 2, reach)
        XCTAssertEqual(top.panelCenter.x, top.handleCenter.x)

        let bottom = layout(.bottom, 0.5)
        XCTAssertGreaterThan(bottom.panelSize.width, bottom.panelSize.height)
        XCTAssertLessThanOrEqual(bottom.panelCenter.y + bottom.panelSize.height / 2, portrait.height - reach)
    }

    func testButtonsNearACornerArePulledBackInside() {
        for (edge, fraction) in [(.left, 0), (.left, 1), (.right, 0), (.top, 0), (.top, 1), (.bottom, 1)] as [(ScreenDockEdge, CGFloat)] {
            let dock = layout(edge, fraction, buttons: 4)
            let panel = CGRect(
                x: dock.panelCenter.x - dock.panelSize.width / 2,
                y: dock.panelCenter.y - dock.panelSize.height / 2,
                width: dock.panelSize.width,
                height: dock.panelSize.height
            )
            XCTAssertTrue(CGRect(origin: .zero, size: portrait).contains(panel), "\(edge) \(fraction): \(panel)")
        }
    }

    func testAColumnWithNoRoomOnAFoldedTrackpadComesOutAsARow() {
        // What a keyboard leaves of a half-folded iPhone Duo's trackpad half.
        let strip = CGSize(width: 669, height: 113)
        var dock = layout(.right, 0.5, in: strip, buttons: 4)
        XCTAssertTrue(dock.stacksVertically, "a column on a side edge, unless asked otherwise")

        dock.rowWhenShort = true
        XCTAssertFalse(dock.stacksVertically)
        XCTAssertGreaterThan(dock.panelSize.width, dock.panelSize.height)
        let panel = CGRect(
            x: dock.panelCenter.x - dock.panelSize.width / 2,
            y: dock.panelCenter.y - dock.panelSize.height / 2,
            width: dock.panelSize.width,
            height: dock.panelSize.height
        )
        XCTAssertTrue(CGRect(origin: .zero, size: strip).contains(panel), "\(panel)")
        XCTAssertLessThanOrEqual(
            panel.maxX, dock.handleCenter.x - ScreenDockLayout.handle / 2,
            "beside the handle, away from the edge"
        )

        // With the keyboard down there is room, and it is a column again.
        var roomy = layout(.right, 0.5, in: CGSize(width: 669, height: 444), buttons: 4)
        roomy.rowWhenShort = true
        XCTAssertTrue(roomy.stacksVertically)
        XCTAssertGreaterThan(roomy.panelSize.height, roomy.panelSize.width)

        // The top and bottom edges were rows already.
        var top = layout(.top, 0.5, in: strip, buttons: 4)
        top.rowWhenShort = true
        XCTAssertFalse(top.stacksVertically)
    }

    func testTheDockKeepsItsPlaceAlongTheEdgeWhenTheScreenTurns() {
        let landscape = CGSize(width: 750, height: 381)
        let turned = layout(.right, 0.25, in: landscape)
        XCTAssertEqual(turned.handleCenter.y, 0.25 * 381, accuracy: 0.001)
        XCTAssertEqual(turned.handleCenter.x, 750 - ScreenDockLayout.margin - ScreenDockLayout.handle / 2)
    }

    func testThePlaceAndStateOfTheDockAreKept() {
        XCTAssertEqual(ScreenDockPreferences.placement(in: defaults), .initial)
        XCTAssertTrue(ScreenDockPreferences.expanded(in: defaults), "buttons out on a first share")

        let placed = ScreenDockPlacement(edge: .bottom, fraction: 0.75)
        ScreenDockPreferences.store(placed, in: defaults)
        ScreenDockPreferences.store(expanded: false, in: defaults)
        XCTAssertEqual(ScreenDockPreferences.placement(in: defaults), placed)
        XCTAssertFalse(ScreenDockPreferences.expanded(in: defaults))
    }

    func testButtonCountAccountsForDisplayModeAndMonitorSwitcher() {
        XCTAssertEqual(ScreenDockLayout.buttonCount(hasDisplayModes: false, hasMonitorSwitcher: false), 3)
        XCTAssertEqual(ScreenDockLayout.buttonCount(hasDisplayModes: true, hasMonitorSwitcher: false), 4)
        XCTAssertEqual(ScreenDockLayout.buttonCount(hasDisplayModes: false, hasMonitorSwitcher: true), 4)
        XCTAssertEqual(ScreenDockLayout.buttonCount(hasDisplayModes: true, hasMonitorSwitcher: true), 5)

        let five = layout(.right, 0.5, buttons: 5)
        let expectedLength = 5 * ScreenDockLayout.button + 2 * ScreenDockLayout.padding
        XCTAssertEqual(five.panelSize.height, expectedLength)

        // Five buttons still stay inside the safe area near every corner.
        for (edge, fraction) in [(.left, 0), (.right, 1), (.top, 0), (.bottom, 1)] as [(ScreenDockEdge, CGFloat)] {
            let dock = layout(edge, fraction, buttons: 5)
            let panel = CGRect(
                x: dock.panelCenter.x - dock.panelSize.width / 2,
                y: dock.panelCenter.y - dock.panelSize.height / 2,
                width: dock.panelSize.width,
                height: dock.panelSize.height
            )
            XCTAssertTrue(CGRect(origin: .zero, size: portrait).contains(panel), "\(edge) \(fraction): \(panel)")
        }

        // On a short Duo trackpad strip, five buttons also fall back to a row.
        var stripDock = layout(.right, 0.5, in: CGSize(width: 669, height: 113), buttons: 5)
        stripDock.rowWhenShort = true
        XCTAssertFalse(stripDock.stacksVertically)
        XCTAssertEqual(stripDock.panelSize.width, expectedLength)
    }
}
