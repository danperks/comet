// The `/` menu from Swift: the core's menu through the FFI (the token rule,
// filtering and the catalog cache are tested in crates/client/src/slash.rs),
// UTF-16 offsets as a text view counts them, and the card that paints it.

import UIKit
import XCTest
@testable import Zeron

final class SlashMenuTests: XCTestCase {
    private func demoClient() throws -> (CoreClient, URL) {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("slash-\(UUID().uuidString)")
        let config = CoreConfig(edgeUrl: "https://edge.invalid", dataDir: dir.path, deviceId: "ios-test",
                                deviceName: "Test", platform: "ios", appVersion: "0")
        let client = try CoreClient(config: config, credentials: .demo(options: AppModel.demoOptions()),
                                    listener: SilentListener())
        return (client, dir)
    }

    func testATokenOpensTheMenuAndTheDemoHostCannotFillIt() async throws {
        let (client, dir) = try demoClient()
        defer { client.shutdown(); try? FileManager.default.removeItem(at: dir) }
        let chat = try XCTUnwrap(client.workspace().front.recent.first { $0.harness != nil }?.id)
        let source = client.slashMenu(chatId: chat)
        let text = "fix it 🧑 /co"
        let menu = try XCTUnwrap(source.menu(text: text, cursor: UInt32((text as NSString).length)))
        XCTAssertEqual(menu.query, "co")
        XCTAssertEqual(Int(menu.start), (text as NSString).range(of: "/co").location, "UTF-16, like the text view")
        XCTAssertTrue(menu.loading)
        XCTAssertNil(source.menu(text: "no command", cursor: 10))
        do {
            try await source.load()
            XCTFail("the demo has no host to ask")
        } catch {
            XCTAssertNotNil(error as? CoreError)
        }
        XCTAssertNil(client.slashMenu(chatId: "no-such-chat").menu(text: "/co", cursor: 3))
    }

    func testAPickWritesTheCommandAndPlacesTheCaretAfterIt() throws {
        let (client, dir) = try demoClient()
        defer { client.shutdown(); try? FileManager.default.removeItem(at: dir) }
        let source = client.slashMenu(chatId: "any")
        let edit = try XCTUnwrap(source.accept(text: "🧑 /re the log", cursor: 6, name: "review"))
        XCTAssertEqual(edit.text, "🧑 /review the log")
        XCTAssertEqual(Int(edit.cursor), ("🧑 /review " as NSString).length)
        XCTAssertNil(source.accept(text: "plain", cursor: 5, name: "review"))
    }

    @MainActor
    func testTheCardListsRowsUnderALoadingLine() {
        let card = SlashMenuCard()
        var picked: String?
        card.onPick = { picked = $0 }
        card.show(rows: [], loading: true)
        XCTAssertTrue(card.isLoadingShown)
        XCTAssertEqual(card.names, [])
        card.show(rows: [SlashCommandRow(name: "compact", subtitle: "Summarise"),
                         SlashCommandRow(name: "review", subtitle: "")], loading: false)
        XCTAssertFalse(card.isLoadingShown)
        XCTAssertEqual(card.names, ["compact", "review"])
        let button = card.findButton("slash-1")
        button?.sendActions(for: .primaryActionTriggered)
        XCTAssertEqual(picked, "review")
    }
}

private extension UIView {
    func findButton(_ id: String) -> UIButton? {
        if let b = self as? UIButton, b.accessibilityIdentifier == id { return b }
        for v in subviews { if let b = v.findButton(id) { return b } }
        return nil
    }
}

private final class SilentListener: ClientListener, @unchecked Sendable {
    func onEvent(event: ClientEvent) {}
}
