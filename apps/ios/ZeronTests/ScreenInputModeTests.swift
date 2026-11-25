import XCTest
@testable import Zeron

@MainActor
final class ScreenInputModeTests: XCTestCase {
    private var defaults: UserDefaults!
    private let suite = "ScreenInputModeTests"

    override func setUp() {
        super.setUp()
        defaults = UserDefaults(suiteName: suite)
        defaults.removePersistentDomain(forName: suite)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        super.tearDown()
    }

    func testTheModeStartsAsTrackpadAndIsKept() {
        let first = ScreenInputController(defaults: defaults)
        XCTAssertEqual(first.mode, .trackpad)

        first.mode = first.mode.other
        XCTAssertEqual(first.mode, .touch)
        XCTAssertEqual(ScreenInputController(defaults: defaults).mode, .touch, "the next share opens in it")

        first.mode = first.mode.other
        XCTAssertEqual(ScreenInputController(defaults: defaults).mode, .trackpad)
    }

    func testATouchTapMovesTheCursorThereAndClicksThere() {
        let controller = ScreenInputController(defaults: defaults)
        controller.tap(at: CGPoint(x: 0.25, y: 0.8))
        XCTAssertEqual(controller.cursor, CGPoint(x: 0.25, y: 0.8))

        let events = controller.flush()?.events ?? []
        XCTAssertEqual(events.count, 3)
        guard case let .pointerMove(mx, my) = events[0],
              case let .pointerButton(downButton, true, dx, dy) = events[1],
              case let .pointerButton(upButton, false, ux, uy) = events[2]
        else { return XCTFail("expected move, press, release") }
        XCTAssertEqual(mx, 0.25)
        XCTAssertEqual(my, 0.8)
        XCTAssertEqual(downButton, .left)
        XCTAssertEqual(upButton, .left)
        XCTAssertEqual([dx, ux], [0.25, 0.25])
        XCTAssertEqual([dy, uy], [0.8, 0.8])
    }

    func testATrackpadTapClicksWhereTheCursorIs() {
        let controller = ScreenInputController(defaults: defaults)
        controller.tap()
        let events = controller.flush()?.events ?? []
        XCTAssertEqual(events.count, 2, "no move: the cursor stays put")
        guard case let .pointerButton(_, true, x, y) = events[0] else { return XCTFail("expected a press") }
        XCTAssertEqual(x, 0.5)
        XCTAssertEqual(y, 0.5)
    }

    func testATouchRightClickLandsUnderTheFingers() {
        let controller = ScreenInputController(defaults: defaults)
        controller.tap(at: CGPoint(x: 0.1, y: 0.2), button: .right)
        guard case let .pointerButton(button, true, x, y)? = controller.flush()?.events.dropFirst().first else {
            return XCTFail("expected a press")
        }
        XCTAssertEqual(button, .right)
        XCTAssertEqual(x, 0.1)
        XCTAssertEqual(y, 0.2)
    }

    func testATouchDragPressesUnderTheFingerAndFollowsIt() {
        let controller = ScreenInputController(defaults: defaults)
        controller.setDragging(true, at: CGPoint(x: 0.2, y: 0.2))
        XCTAssertTrue(controller.dragging)
        controller.move(toNormalized: CGPoint(x: 0.6, y: 0.4))
        // Off the picture pins to its edge instead of leaving it.
        controller.move(toNormalized: CGPoint(x: 1.4, y: -0.3))
        XCTAssertEqual(controller.cursor, CGPoint(x: 1, y: 0))
        controller.setDragging(false)
        XCTAssertFalse(controller.dragging)

        let events = controller.flush()?.events ?? []
        XCTAssertEqual(events.count, 4, "move, press, newest move, release")
        guard case let .pointerButton(.left, true, px, py) = events[1],
              case let .pointerMove(mx, my) = events[2],
              case let .pointerButton(.left, false, rx, ry) = events[3]
        else { return XCTFail("expected press, move, release") }
        XCTAssertEqual(px, 0.2)
        XCTAssertEqual(py, 0.2)
        XCTAssertEqual([mx, my], [1, 0])
        XCTAssertEqual([rx, ry], [1, 0])
    }

    func testAPointOnThePictureIsNormalizedAndTheLetterboxIsNot() {
        // A zoomed, panned picture: any rect in the view's space.
        let picture = CGRect(x: 20, y: 100, width: 400, height: 200)
        XCTAssertEqual(normalizedPoint(CGPoint(x: 20, y: 100), inPicture: picture), .zero)
        XCTAssertEqual(normalizedPoint(CGPoint(x: 420, y: 300), inPicture: picture), CGPoint(x: 1, y: 1))
        XCTAssertEqual(normalizedPoint(CGPoint(x: 120, y: 250), inPicture: picture), CGPoint(x: 0.25, y: 0.75))

        XCTAssertNil(normalizedPoint(CGPoint(x: 19, y: 150), inPicture: picture))
        XCTAssertNil(normalizedPoint(CGPoint(x: 120, y: 301), inPicture: picture))
        XCTAssertNil(normalizedPoint(CGPoint(x: 10, y: 10), inPicture: .zero))
    }

    func testATouchSoonAfterATapCanBecomeADrag() {
        // Trackpad: anywhere on the glass, as long as it is soon.
        XCTAssertTrue(ScreenTapFollowUp.continuesIntoDrag(elapsed: 0.2, distance: 300, mode: .trackpad))
        XCTAssertFalse(ScreenTapFollowUp.continuesIntoDrag(elapsed: 0.5, distance: 0, mode: .trackpad))
        XCTAssertFalse(ScreenTapFollowUp.continuesIntoDrag(elapsed: -1, distance: 0, mode: .trackpad))

        // Touch: soon and near. A touch elsewhere is a tap or a scroll there.
        XCTAssertTrue(ScreenTapFollowUp.continuesIntoDrag(elapsed: 0.2, distance: 40, mode: .touch))
        XCTAssertFalse(ScreenTapFollowUp.continuesIntoDrag(elapsed: 0.2, distance: 60, mode: .touch))
        XCTAssertFalse(ScreenTapFollowUp.continuesIntoDrag(elapsed: 0.5, distance: 10, mode: .touch))
    }

    func testAQuickSecondTapNearbyRepeatsTheFirst() {
        XCTAssertTrue(ScreenTapFollowUp.repeatsTap(elapsed: 0.2, distance: 12))
        XCTAssertFalse(ScreenTapFollowUp.repeatsTap(elapsed: 0.2, distance: 30), "a neighbouring target")
        XCTAssertFalse(ScreenTapFollowUp.repeatsTap(elapsed: 0.6, distance: 2), "two separate clicks")
    }
}
