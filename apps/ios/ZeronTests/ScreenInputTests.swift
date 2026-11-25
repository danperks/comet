import QuartzCore
import XCTest
@testable import Zeron

@MainActor
final class ScreenInputTests: XCTestCase {
    func testAspectFitCentersAndScales() {
        // 16:9 video in a portrait container pillar-boxes vertically.
        let rect = aspectFitRect(
            video: CGSize(width: 1920, height: 1080),
            in: CGSize(width: 390, height: 844)
        )
        XCTAssertNotNil(rect)
        XCTAssertEqual(rect!.width, 390, accuracy: 0.01)
        XCTAssertEqual(rect!.height, 390 * 1080 / 1920, accuracy: 0.01)
        XCTAssertEqual(rect!.midY, 422, accuracy: 0.01)
        XCTAssertEqual(rect!.minX, 0, accuracy: 0.01)

        XCTAssertNil(aspectFitRect(video: .zero, in: CGSize(width: 100, height: 100)))
    }

    func testPointerTravelBelowThresholdStaysAClick() {
        XCTAssertFalse(pointerTravelStartsDrag(CGSize(width: 3, height: 4), threshold: 8))
        XCTAssertFalse(pointerTravelStartsDrag(.zero, threshold: 8))
        XCTAssertTrue(pointerTravelStartsDrag(CGSize(width: 8, height: 0), threshold: 8))
        XCTAssertTrue(pointerTravelStartsDrag(CGSize(width: 6, height: 6), threshold: 8))
    }

    func testMoveClampsAndCoalesces() {
        let controller = ScreenInputController()
        let surface = CGSize(width: 100, height: 100)

        // Two moves coalesce to one event at the newest position.
        controller.move(by: CGSize(width: 10, height: 0), over: surface)
        controller.move(by: CGSize(width: 10, height: 0), over: surface)
        let batch = controller.flush()
        XCTAssertEqual(batch?.sequence, 1)
        XCTAssertEqual(batch?.events.count, 1)

        // A huge sweep pins the cursor at the edge instead of wrapping.
        controller.move(by: CGSize(width: 10_000, height: 10_000), over: surface)
        XCTAssertEqual(controller.cursor.x, 1)
        XCTAssertEqual(controller.cursor.y, 1)

        // Nothing queued after a flush drained everything.
        _ = controller.flush()
        XCTAssertNil(controller.flush())
    }

    func testScrollsSumAndClicksPassThrough() {
        let controller = ScreenInputController()

        controller.scroll(by: CGSize(width: 0, height: 24))
        controller.scroll(by: CGSize(width: 0, height: 24))
        controller.tap()
        controller.tap()

        let batch = controller.flush()
        // One summed scroll + two taps of (press, release) each.
        XCTAssertEqual(batch?.events.count, 5)
        guard case let .scroll(dx, dy, _, _)? = batch?.events.first else {
            return XCTFail("first event should be the summed scroll")
        }
        XCTAssertEqual(dx, 0)
        XCTAssertEqual(dy, 2, accuracy: 0.001)
    }

    func testDragTogglesOncePerTransition() {
        let controller = ScreenInputController()
        controller.setDragging(true)
        controller.setDragging(true)
        controller.setDragging(false)
        let batch = controller.flush()
        XCTAssertEqual(batch?.events.count, 2, "duplicate setDragging(true) is a no-op")
        XCTAssertTrue(controller.flush() == nil)
    }

    func testZoomSurfaceCanMoveInNormalizedFrameSpace() {
        let controller = ScreenInputController()
        controller.move(byNormalized: CGPoint(x: 0.25, y: -0.75))
        XCTAssertEqual(controller.cursor.x, 0.75)
        XCTAssertEqual(controller.cursor.y, 0)
        guard case let .pointerMove(x, y)? = controller.flush()?.events.first else {
            return XCTFail("expected pointer move")
        }
        XCTAssertEqual(x, 0.75)
        XCTAssertEqual(y, 0)
    }

    func testKeyTransactionKeepsPressAndReleaseAdjacent() {
        let controller = ScreenInputController()
        controller.pressKey(0x08, modifiers: [.command, .shift])
        let events = controller.flush()?.events
        XCTAssertEqual(events?.count, 2)
        guard case let .key(downCode, down, downModifiers)? = events?.first,
              case let .key(upCode, up, upModifiers)? = events?.last
        else {
            return XCTFail("expected key transaction")
        }
        XCTAssertEqual(downCode, 0x08)
        XCTAssertTrue(down)
        XCTAssertEqual(downModifiers, [.command, .shift])
        XCTAssertEqual(upCode, downCode)
        XCTAssertFalse(up)
        XCTAssertEqual(upModifiers, downModifiers)
    }

    func testLargeKeyboardBurstStaysInsideDatagramBudget() {
        let controller = ScreenInputController()
        for _ in 0..<200 {
            controller.pressKey(0x00)
        }
        let first = controller.flush()
        XCTAssertNotNil(first)
        XCTAssertLessThanOrEqual(first?.encode().count ?? .max, ScreenWire.maxDatagramLength)
        XCTAssertNotNil(controller.flush(), "the remainder should stay queued")
    }

    func testAuthoritativeCursorReconcilesWithoutEchoing() {
        let controller = ScreenInputController()
        controller.updateAuthoritativeCursor(
            x: 1_440,
            y: 540,
            visible: true,
            videoSize: CGSize(width: 1_920, height: 1_080)
        )
        XCTAssertEqual(controller.cursor.x, 0.75)
        XCTAssertEqual(controller.cursor.y, 0.5)
        XCTAssertTrue(controller.cursorVisible)
        XCTAssertNil(controller.flush(), "host feedback must not echo another move")

        controller.updateAuthoritativeCursor(
            x: 0,
            y: 0,
            visible: false,
            videoSize: CGSize(width: 1_920, height: 1_080)
        )
        XCTAssertFalse(controller.cursorVisible)
    }

    func testDelayedHostCursorDoesNotPullAnActiveDragBackward() {
        let controller = ScreenInputController()
        controller.move(byNormalized: CGPoint(x: 0.2, y: 0))
        controller.updateAuthoritativeCursor(
            x: 960,
            y: 540,
            visible: true,
            videoSize: CGSize(width: 1_920, height: 1_080),
            at: CACurrentMediaTime()
        )
        XCTAssertEqual(controller.cursor.x, 0.7, accuracy: 0.001)

        controller.updateAuthoritativeCursor(
            x: 1_152,
            y: 540,
            visible: true,
            videoSize: CGSize(width: 1_920, height: 1_080),
            at: CACurrentMediaTime() + 1
        )
        XCTAssertEqual(controller.cursor.x, 0.6, accuracy: 0.001)
    }
}
