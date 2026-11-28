import XCTest
@testable import Zeron

final class ScreenPictureLayoutTests: XCTestCase {
    /// An iPhone Duo's outer screen, and its inner one, in points.
    private let outer = CGSize(width: 466, height: 678)
    private let inner = CGSize(width: 669, height: 951)

    private func sideways(_ size: CGSize) -> CGSize {
        CGSize(width: size.height, height: size.width)
    }

    private func picture(_ width: CGFloat, _ height: CGFloat, in viewport: CGSize, own: Bool = true) -> CGSize {
        ScreenPictureLayout.pictureSize(
            video: CGSize(width: width, height: height), in: viewport, madeForViewport: own
        )
    }

    func testThePictureHasTheWholeViewerNotItsSafeArea() {
        for screen in [outer, sideways(outer), inner, sideways(inner)] {
            let bounds = CGRect(origin: .zero, size: screen)
            XCTAssertEqual(ScreenPictureLayout.viewport(in: bounds, fold: nil), bounds)
        }
    }

    func testAHalfFoldedViewerGivesThePictureItsFarHalf() {
        let panes = ScreenFoldPanes(
            display: CGRect(x: 0, y: 0, width: 669, height: 465),
            controls: CGRect(x: 0, y: 486, width: 669, height: 465)
        )
        XCTAssertEqual(
            ScreenPictureLayout.viewport(in: CGRect(origin: .zero, size: inner), fold: panes),
            panes.display
        )
    }

    /// What the host streams for each of the Duo's views, lowest tier and
    /// highest (`QualityLadder::share_virtual`): the view's shape to within
    /// its rounding, which would be up to a point and a half of black.
    func testADisplayMadeForTheViewCoversIt() {
        XCTAssertEqual(picture(720, 1046, in: outer), outer)
        XCTAssertEqual(picture(1320, 1920, in: outer), outer)
        XCTAssertEqual(picture(1046, 720, in: sideways(outer)), sideways(outer))
        XCTAssertEqual(picture(1920, 1320, in: sideways(outer)), sideways(outer))
        XCTAssertEqual(picture(720, 1022, in: inner), inner)
        XCTAssertEqual(picture(1620, 2304, in: inner), inner)
        XCTAssertEqual(picture(1022, 720, in: sideways(inner)), sideways(inner))
        XCTAssertEqual(picture(2376, 1672, in: sideways(inner)), sideways(inner))
        // Half-folded: the far half of the inner screen.
        let half = CGSize(width: 669, height: 465)
        XCTAssertEqual(picture(1034, 720, in: half), half)
        XCTAssertEqual(picture(1920, 1336, in: half), half)
    }

    /// A display made for the outer screen's safe area (382 × 644 of
    /// 466 × 678) does not cover the screen: it is fitted, and the surface
    /// centres it. Only a display made for the whole view fills it.
    func testADisplayOfAnotherShapeIsFittedNotStretched() {
        let fitted = picture(1280, 2156, in: outer)
        XCTAssertEqual(fitted.width, 402.5, accuracy: 0.1)
        XCTAssertEqual(fitted.height, 678, accuracy: 0.001)

        // Turned on its side: the upright display's picture until the new
        // display's arrives.
        let turning = picture(1320, 1920, in: sideways(outer))
        XCTAssertEqual(turning.width, 320.4, accuracy: 0.1)
        XCTAssertEqual(turning.height, 466, accuracy: 0.001)
    }

    func testAMirroredMonitorIsFittedAndNeverStretched() {
        let wide = picture(3440, 1440, in: outer, own: false)
        XCTAssertEqual(wide.width, 466, accuracy: 0.001)
        XCTAssertEqual(wide.height, 195.07, accuracy: 0.01)

        // Even one nearly the view's shape keeps its own.
        let near = picture(720, 1046, in: outer, own: false)
        XCTAssertEqual(near.width, 466, accuracy: 0.001)
        XCTAssertEqual(near.height, 676.99, accuracy: 0.01)
    }

    func testNothingToLayOutIsNoPicture() {
        XCTAssertEqual(picture(1320, 1920, in: .zero), .zero)
        XCTAssertEqual(picture(0, 0, in: outer), .zero)
    }
}
