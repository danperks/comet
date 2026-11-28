import UIKit
import XCTest
@testable import Zeron

/// The navigation bar rebuilds itself each time its title says its size changed,
/// so the title must only say so when it did.
@MainActor
final class SessionTitleButtonTests: XCTestCase {
    func testUnchangedTitleStaysQuietWhenItsConfigurationIsAppliedAgain() {
        let button = SessionTitleButton(frame: CGRect(x: 0, y: 0, width: 200, height: 44))
        let icon = UIImage(systemName: "sparkles")
        button.set(title: "Fix the hang", subtitle: "Zeron", icon: icon)
        let bar = TitleHost(frame: CGRect(x: 0, y: 0, width: 400, height: 54))
        bar.addSubview(button)
        apply(button)
        bar.sizeChanges = 0

        for _ in 0..<5 { apply(button) }
        XCTAssertEqual(bar.sizeChanges, 0)

        button.set(title: "A rather longer session title", subtitle: "Zeron", icon: icon)
        apply(button)
        XCTAssertGreaterThan(bar.sizeChanges, 0)
    }

    /// `UIButton.init(frame:)` invalidates the size while it sets the frame,
    /// before the button has a configuration. Measuring it then throws.
    func testTheTitleCanBeMadeWithOrWithoutAFrame() {
        let bare = SessionTitleButton()
        let framed = SessionTitleButton(frame: CGRect(x: 0, y: 0, width: 200, height: 44))
        for button in [bare, framed] {
            XCTAssertNotNil(button.configuration)
            XCTAssertEqual(button.intrinsicContentSize, CGSize(width: 80, height: 44))
        }
    }

    /// The first size after `init` still reaches the navigation bar.
    func testANewTitleAnnouncesItsFirstSize() {
        let button = SessionTitleButton()
        let bar = TitleHost(frame: CGRect(x: 0, y: 0, width: 400, height: 54))
        bar.addSubview(button)
        button.set(title: "Fix the crash", subtitle: "Zeron", icon: nil)
        apply(button)
        XCTAssertGreaterThan(bar.sizeChanges, 0)
    }

    /// What UIKit does after the button moves window or changes state.
    private func apply(_ button: SessionTitleButton) {
        button.setNeedsUpdateConfiguration()
        button.layoutIfNeeded()
        _ = button.systemLayoutSizeFitting(CGSize(width: 200, height: 44))
    }
}

/// Hears what the navigation bar's title host hears from its child.
private final class TitleHost: UIView {
    var sizeChanges = 0

    @objc(_intrinsicContentSizeInvalidatedForChildView:)
    func childInvalidated(_ child: UIView) { sizeChanges += 1 }
}
