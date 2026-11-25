// The session bar's reading of an Agent coordinator: device name under the
// title, the Agent's own icon, and no New chat. Ordinary chats and side
// chats keep the subtitle they were given.

import XCTest
@testable import Zeron

final class AgentSessionChromeTests: XCTestCase {
    private func look() -> AgentLook {
        AgentLook(glyph: .initial(letter: "Z"), tintRgb: 0x5B43E8, colorIndex: 2)
    }

    func testCoordinatorShowsItsDeviceAndHidesNewChat() {
        let look = look()
        let chrome = agentSessionChrome(
            isSideChat: false,
            subtitle: "No project @ MacBook Pro",
            coordinator: AgentCoordinatorChrome(deviceName: "MacBook Pro", look: look)
        )
        XCTAssertEqual(chrome.subtitle, "MacBook Pro")
        XCTAssertFalse(chrome.subtitle.contains("No project"))
        XCTAssertFalse(chrome.showsNewChat)
        XCTAssertEqual(chrome.agentLook, look)
    }

    func testCoordinatorWithoutADeviceHasAnEmptySubtitle() {
        let look = look()
        let chrome = agentSessionChrome(
            isSideChat: false,
            subtitle: "No project @ Host",
            coordinator: AgentCoordinatorChrome(deviceName: nil, look: look)
        )
        XCTAssertEqual(chrome.subtitle, "")
        XCTAssertFalse(chrome.showsNewChat)
        XCTAssertEqual(chrome.agentLook, look)

        let blank = agentSessionChrome(
            isSideChat: false,
            subtitle: "No project",
            coordinator: AgentCoordinatorChrome(deviceName: "  ", look: look)
        )
        XCTAssertEqual(blank.subtitle, "")
        XCTAssertFalse(blank.showsNewChat)
    }

    func testProjectlessChatKeepsNoProjectAtHost() {
        let chrome = agentSessionChrome(
            isSideChat: false,
            subtitle: "No project @ Host",
            coordinator: nil
        )
        XCTAssertEqual(chrome.subtitle, "No project @ Host")
        XCTAssertTrue(chrome.showsNewChat)
        XCTAssertNil(chrome.agentLook)
    }

    func testSideChatKeepsItsSubtitleAndTheProjectMark() {
        let chrome = agentSessionChrome(
            isSideChat: true,
            subtitle: "Release train",
            coordinator: AgentCoordinatorChrome(deviceName: "MacBook Pro", look: look())
        )
        XCTAssertEqual(chrome.subtitle, "Release train")
        XCTAssertTrue(chrome.showsNewChat)
        XCTAssertNil(chrome.agentLook)
    }

    @MainActor
    func testAgentTileSnapshotsAtTheBarAndDeckSizes() {
        let look = AgentLook(glyph: .initial(letter: "Z"), tintRgb: 0x5B43E8, colorIndex: 1)
        for side in [CGFloat(22), 40] {
            let image = AgentTileView.image(look, side: side)
            XCTAssertEqual(image.size, CGSize(width: side, height: side))
            XCTAssertEqual(image.renderingMode, .alwaysOriginal)
            let center = Self.pixel(image, at: CGPoint(x: 0.5, y: 0.5))
            let edge = Self.pixel(image, at: CGPoint(x: 0.16, y: 0.5))
            XCTAssertGreaterThan(center.a, 10, "tile at \(side) rendered blank")
            XCTAssertGreaterThan(edge.a, 10, "tile at \(side) has no fill")
            // The initial sits in the middle, on the tint, so the two differ.
            XCTAssertFalse(center.rgb == edge.rgb, "tile at \(side) drew no letter")
        }
    }

    private struct Pixel: Equatable {
        var r: UInt8
        var g: UInt8
        var b: UInt8
        var a: UInt8
        var rgb: (UInt8, UInt8, UInt8) { (r, g, b) }
    }

    private static func pixel(_ image: UIImage, at unit: CGPoint) -> Pixel {
        guard let cg = image.cgImage else { return Pixel(r: 0, g: 0, b: 0, a: 0) }
        let width = cg.width
        let height = cg.height
        guard width > 0, height > 0 else { return Pixel(r: 0, g: 0, b: 0, a: 0) }
        var pixels = [UInt8](repeating: 0, count: width * height * 4)
        guard let ctx = CGContext(
            data: &pixels,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: width * 4,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return Pixel(r: 0, g: 0, b: 0, a: 0) }
        ctx.draw(cg, in: CGRect(x: 0, y: 0, width: width, height: height))
        let x = min(width - 1, max(0, Int((CGFloat(width) * unit.x).rounded(.down))))
        let y = min(height - 1, max(0, Int((CGFloat(height) * unit.y).rounded(.down))))
        let i = (y * width + x) * 4
        return Pixel(r: pixels[i], g: pixels[i + 1], b: pixels[i + 2], a: pixels[i + 3])
    }
}
