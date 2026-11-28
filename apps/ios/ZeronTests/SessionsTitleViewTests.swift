import UIKit
import XCTest
@testable import Zeron

@MainActor
final class SessionsTitleViewTests: XCTestCase {
    func testSessionsViewControllerInstallsBrandedTitleViewAndKeepsTitleForBackButton() throws {
        let vc = SessionsViewController(app: AppModel())
        let nav = MainTabController.nav(vc)
        let host = UIWindow(frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        host.rootViewController = nav
        host.makeKeyAndVisible()
        host.layoutIfNeeded()
        nav.navigationBar.layoutIfNeeded()

        XCTAssertEqual(vc.title, "Zeron")
        XCTAssertEqual(vc.navigationItem.title, "Zeron")
        XCTAssertEqual(vc.navigationItem.largeTitleDisplayMode, .never)

        let titleView = try XCTUnwrap(vc.navigationItem.titleView as? SessionsTitleView)
        XCTAssertNotNil(titleView.superview, "navigation bar must mount titleView instead of an inline large title")
        XCTAssertTrue(titleView.isDescendant(of: nav.navigationBar))
        XCTAssertEqual(titleView.axis, .horizontal)
        XCTAssertEqual(titleView.alignment, .center)
        XCTAssertEqual(titleView.spacing, SessionsTitleView.markSpacing)
        XCTAssertTrue(titleView.translatesAutoresizingMaskIntoConstraints)
        XCTAssertEqual(titleView.arrangedSubviews.count, 2)
        XCTAssertTrue(titleView.arrangedSubviews[0] === titleView.markView)
        XCTAssertTrue(titleView.arrangedSubviews[1] === titleView.titleLabel)

        let image = try XCTUnwrap(titleView.markView.image)
        XCTAssertEqual(image.renderingMode, .alwaysTemplate)
        XCTAssertEqual(titleView.markView.contentMode, .scaleAspectFit)
        XCTAssertFalse(titleView.markView.isAccessibilityElement)

        XCTAssertEqual(titleView.titleLabel.text, "Zeron")
        XCTAssertEqual(titleView.titleLabel.font, Fonts.ui(.sansSemibold, 17))
        XCTAssertEqual(titleView.titleLabel.accessibilityLabel, "Zeron")
        XCTAssertTrue(titleView.titleLabel.accessibilityTraits.contains(.header))
        XCTAssertTrue(titleView.titleLabel.accessibilityTraits.contains(.staticText))

        // Stack stays a non-accessibility container so XCUITest's
        // `app.staticTexts["Zeron"]` continues to see `titleLabel`.
        XCTAssertFalse(titleView.isAccessibilityElement)
        XCTAssertEqual(titleView.accessibilityLabel, "Zeron")
        XCTAssertTrue(titleView.accessibilityTraits.contains(.header))

        // Pushing a child screen keeps "Zeron" as the back button title.
        let child = UIViewController()
        child.title = "Pinned"
        nav.pushViewController(child, animated: false)
        host.layoutIfNeeded()
        XCTAssertEqual(nav.navigationBar.backItem?.title, "Zeron")
    }

    func testTitleViewUsesDynamicPaletteForLightAndDarkModes() {
        let titleView = SessionsTitleView()
        let light = UITraitCollection(userInterfaceStyle: .light)
        let dark = UITraitCollection(userInterfaceStyle: .dark)

        let markLight = titleView.markView.tintColor.resolvedColor(with: light)
        let markDark = titleView.markView.tintColor.resolvedColor(with: dark)
        let labelLight = titleView.titleLabel.textColor.resolvedColor(with: light)
        let labelDark = titleView.titleLabel.textColor.resolvedColor(with: dark)

        XCTAssertEqual(markLight, Palette.text.resolvedColor(with: light))
        XCTAssertEqual(markDark, Palette.text.resolvedColor(with: dark))
        XCTAssertEqual(labelLight, Palette.text.resolvedColor(with: light))
        XCTAssertEqual(labelDark, Palette.text.resolvedColor(with: dark))
        XCTAssertNotEqual(markLight, markDark)
    }

    func testTitleViewLaysOutSquareGlyphBesideLabelWithinNarrowSidebarBudget() {
        let titleView = SessionsTitleView()
        let size = titleView.systemLayoutSizeFitting(UIView.layoutFittingCompressedSize)
        XCTAssertGreaterThan(size.width, 0)
        XCTAssertGreaterThan(size.height, 0)
        // Narrowest unfolded iPhone Duo sidebar is 280pt with two trailing bar
        // buttons (~108pt), leaving ~148pt for the title.
        XCTAssertLessThan(size.width, 130)
        XCTAssertLessThanOrEqual(size.height, 44)

        titleView.frame = CGRect(origin: .zero, size: size)
        titleView.layoutIfNeeded()
        XCTAssertEqual(titleView.markView.frame.width, titleView.markView.frame.height, accuracy: 0.5)
        XCTAssertEqual(titleView.markView.frame.width, SessionsTitleView.markSide(), accuracy: 0.5)
        XCTAssertGreaterThan(titleView.titleLabel.frame.minX, titleView.markView.frame.maxX)
        XCTAssertEqual(titleView.titleLabel.frame.midY, titleView.markView.frame.midY, accuracy: 1.0)
    }
}
