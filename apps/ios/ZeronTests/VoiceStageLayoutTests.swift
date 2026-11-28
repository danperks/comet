import UIKit
import XCTest
@testable import Zeron

@MainActor
final class VoiceStageLayoutTests: XCTestCase {
    func testControlsStayInsideANarrowTrailingInset() {
        let vc = VoiceStageViewController(app: AppModel())
        vc.additionalSafeAreaInsets = UIEdgeInsets(top: 20, left: 0, bottom: 20, right: 80)
        let host = UIWindow(frame: CGRect(x: 0, y: 0, width: 360, height: 1024))
        host.rootViewController = vc
        host.makeKeyAndVisible()
        vc.showEveryControlForTest()

        let safe = vc.view.safeAreaLayoutGuide.layoutFrame.insetBy(dx: 0, dy: 0)
        for id in ["voice-minimize", "voice-transcript", "voice-mute", "voice-route", "voice-end", "voice-retry", "voice-close"] {
            let control = view(vc.view, id: id)
            let frame = control.convert(control.bounds, to: vc.view)
            XCTAssertFalse(frame.isEmpty, id)
            XCTAssertTrue(safe.insetBy(dx: -1, dy: -1).contains(frame), "\(id) \(frame) outside \(safe)")
        }
    }

    func testAPhoneWidthKeepsOneControlsRow() {
        let vc = VoiceStageViewController(app: AppModel())
        let host = UIWindow(frame: CGRect(x: 0, y: 0, width: 402, height: 874))
        host.rootViewController = vc
        host.makeKeyAndVisible()
        for id in ["voice-retry", "voice-close"] {
            view(vc.view, id: id).isHidden = true
        }
        vc.view.setNeedsLayout()
        vc.view.layoutIfNeeded()
        vc.view.layoutIfNeeded()
        let mute = view(vc.view, id: "voice-mute")
        let end = view(vc.view, id: "voice-end")
        let muteFrame = mute.convert(mute.bounds, to: vc.view)
        let endFrame = end.convert(end.bounds, to: vc.view)
        XCTAssertEqual(muteFrame.midY, endFrame.midY, accuracy: 1)
        XCTAssertGreaterThan(endFrame.minX, muteFrame.maxX)
    }

    private func view(_ root: UIView, id: String) -> UIView {
        if root.accessibilityIdentifier == id { return root }
        for child in root.subviews {
            let found = view(child, id: id)
            if found.accessibilityIdentifier == id { return found }
        }
        return root
    }
}
