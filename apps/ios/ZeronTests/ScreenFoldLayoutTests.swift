import XCTest
@testable import Zeron

final class ScreenFoldLayoutTests: XCTestCase {
    /// An iPhone Duo's inner display stood up like a laptop, in points.
    private let laptop = CGSize(width: 669, height: 951)
    /// Its fold: across the middle, as thick as iOS says to keep clear.
    private let fold = CGRect(x: 0, y: 465, width: 669, height: 21)

    private func panes(
        in container: CGSize? = nil,
        _ frame: CGRect?,
        active: Bool = true,
        posture: ScreenFoldPosture = .partiallyOpen
    ) -> ScreenFoldPanes? {
        ScreenFoldLayout.panes(
            in: container ?? laptop,
            divisions: frame.map { [ScreenFoldDivision(frame: $0, isActive: active)] } ?? [],
            posture: posture
        )
    }

    func testAHalfFoldedDuoHasTheDisplayAboveTheFoldAndTheTrackpadBelow() throws {
        let panes = try XCTUnwrap(panes(fold))
        XCTAssertEqual(panes.display, CGRect(x: 0, y: 0, width: 669, height: 465))
        XCTAssertEqual(panes.controls, CGRect(x: 0, y: 486, width: 669, height: 465))
    }

    func testEachPaneFillsItsHalfAndNeitherReachesIntoTheFold() throws {
        let panes = try XCTUnwrap(panes(fold))
        XCTAssertEqual(panes.display.maxY, fold.minY, "the display ends where the fold starts")
        XCTAssertEqual(panes.controls.minY, fold.maxY, "the trackpad starts where it ends")
        XCTAssertEqual(panes.controls.maxY, laptop.height)
        XCTAssertFalse(panes.display.intersects(fold))
        XCTAssertFalse(panes.controls.intersects(fold))
        XCTAssertEqual(panes.display.height + fold.height + panes.controls.height, laptop.height)
        for pane in [panes.display, panes.controls] {
            XCTAssertEqual(pane.minX, 0)
            XCTAssertEqual(pane.width, laptop.width)
        }
    }

    func testThePanesFollowTheFoldIOSReportsNotTheMiddleOfTheScreen() throws {
        let panes = try XCTUnwrap(panes(CGRect(x: 0, y: 400, width: 669, height: 30)))
        XCTAssertEqual(panes.display.height, 400)
        XCTAssertEqual(panes.controls, CGRect(x: 0, y: 430, width: 669, height: 521))

        // A fold with no thickness: the panes meet on it.
        let thin = try XCTUnwrap(self.panes(CGRect(x: 0, y: 475.5, width: 669, height: 0)))
        XCTAssertEqual(thin.display.maxY, 475.5)
        XCTAssertEqual(thin.controls.minY, 475.5)

        // A region that overhangs the view is the same fold.
        let wide = try XCTUnwrap(self.panes(CGRect(x: -20, y: 465, width: 709, height: 21)))
        XCTAssertEqual(wide, self.panes(fold))
    }

    func testAPhoneThatDoesNotFoldStaysFullScreen() {
        XCTAssertNil(panes(nil, posture: .unknown), "no hinge, no fold")
        XCTAssertNil(panes(in: CGSize(width: 402, height: 874), nil, posture: .unknown))
        XCTAssertNil(panes(nil), "a posture alone is not a fold")
    }

    func testFlatOrShutIsFullScreenAndFoldingSwitchesLive() {
        XCTAssertNil(panes(fold, active: false, posture: .fullyOpen), "lying flat")
        XCTAssertNil(panes(fold, active: false), "the fold is inactive until iOS says to avoid it")
        XCTAssertNil(panes(fold, posture: .fullyOpen), "the hinge has the last word")
        XCTAssertNil(panes(fold, posture: .closed))

        // The same viewer, as the hinge moves: flat, folded, flat again.
        XCTAssertNil(panes(fold, active: false, posture: .fullyOpen))
        XCTAssertNotNil(panes(fold, active: true, posture: .partiallyOpen))
        XCTAssertNil(panes(fold, active: false, posture: .fullyOpen))
    }

    func testAViewerOpenedAlreadyFoldedSplitsBeforeTheHingeIsHeardFrom() {
        XCTAssertEqual(panes(fold, posture: .unknown), panes(fold, posture: .partiallyOpen))
    }

    func testAFoldDownTheScreenStaysFullScreen() {
        // Held like a book: the same display turned, the fold top to bottom.
        let book = CGSize(width: 951, height: 669)
        XCTAssertNil(panes(in: book, CGRect(x: 465, y: 0, width: 21, height: 669)))
    }

    func testAFoldThatLeavesNoRoomForAPaneIsIgnored() {
        XCTAssertNil(panes(CGRect(x: 0, y: 100, width: 669, height: 21)), "no display to speak of")
        XCTAssertNil(panes(CGRect(x: 0, y: 860, width: 669, height: 21)), "no trackpad to speak of")
        XCTAssertNil(panes(CGRect(x: 0, y: 940, width: 669, height: 21)), "at the edge of a window that has one half")
        XCTAssertNil(panes(CGRect(x: 200, y: 465, width: 200, height: 21)), "not a fold across the view")
        XCTAssertNil(panes(in: .zero, fold))
    }

    func testTheFirstFoldThatDividesTheViewIsUsed() {
        let divisions = [
            ScreenFoldDivision(frame: CGRect(x: 0, y: 300, width: 669, height: 21), isActive: false),
            ScreenFoldDivision(frame: fold, isActive: true),
        ]
        XCTAssertEqual(
            ScreenFoldLayout.panes(in: laptop, divisions: divisions, posture: .partiallyOpen),
            panes(fold)
        )
    }

    // MARK: Safe area and keyboard

    /// The laptop posture's safe area: a camera's worth off the top, the home
    /// indicator off the bottom.
    private let safeArea = CGRect(x: 0, y: 24, width: 669, height: 951 - 24 - 21)

    func testANewDisplayIsFittedToTheDisplayPane() throws {
        let panes = try XCTUnwrap(panes(fold))
        // What the surface reports as the picture's room, and so what the
        // host's display is resized to.
        let room = ScreenFoldPanes.room(in: panes.display, safeArea: safeArea)
        XCTAssertEqual(room, CGRect(x: 0, y: 24, width: 669, height: 441))
        XCTAssertLessThanOrEqual(room.maxY, fold.minY, "none of it under the fold")
    }

    func testTheKeyboardTakesItsRoomFromTheTrackpadAndNoneFromTheDisplay() throws {
        let panes = try XCTUnwrap(panes(fold))
        let keyboard: CGFloat = 352
        let withKeyboard = CGRect(x: 0, y: 24, width: 669, height: 951 - 24 - keyboard)

        let trackpad = ScreenFoldPanes.room(in: panes.controls, safeArea: withKeyboard)
        XCTAssertEqual(trackpad, CGRect(x: 0, y: 486, width: 669, height: 113))
        XCTAssertEqual(trackpad.maxY, laptop.height - keyboard, "down to the keyboard")
        XCTAssertGreaterThanOrEqual(laptop.height - keyboard, panes.controls.minY, "which fits below the fold")

        XCTAssertEqual(
            ScreenFoldPanes.room(in: panes.display, safeArea: withKeyboard),
            ScreenFoldPanes.room(in: panes.display, safeArea: safeArea),
            "the display pane is the same with the keyboard up"
        )
    }

    func testTheDockLivesOnTheTrackpadAndMovesUpOnlyWhenTheKeyboardLeavesItNoRoom() throws {
        let panes = try XCTUnwrap(panes(fold))
        let handle: CGFloat = 56

        XCTAssertEqual(
            panes.dockArea(safeArea: safeArea, handle: handle),
            CGRect(x: 0, y: 486, width: 669, height: 444),
            "the whole trackpad, clear of the fold and the home indicator"
        )

        let withKeyboard = CGRect(x: 0, y: 24, width: 669, height: 951 - 24 - 352)
        XCTAssertEqual(panes.dockArea(safeArea: withKeyboard, handle: handle).minY, 486, "still below the fold")

        // A keyboard as tall as the pane: nothing of the trackpad is left.
        let covered = CGRect(x: 0, y: 24, width: 669, height: 951 - 24 - 460)
        XCTAssertEqual(ScreenFoldPanes.room(in: panes.controls, safeArea: covered).height, 5)
        XCTAssertEqual(
            panes.dockArea(safeArea: covered, handle: handle),
            ScreenFoldPanes.room(in: panes.display, safeArea: covered)
        )

        // And one taller than it leaves no trackpad at all.
        let over = CGRect(x: 0, y: 24, width: 669, height: 400)
        XCTAssertEqual(ScreenFoldPanes.room(in: panes.controls, safeArea: over), .zero)
    }
}
