// The phone's plan: the core tracker through the FFI (plan extraction, the
// step in flight and Build are tested in crates/client/src/plan.rs) and the
// views that paint it.

import UIKit
import XCTest
@testable import Zeron

final class PlanTests: XCTestCase {
    func testADemoChatWithoutAPlanHasNoneAndCannotBuild() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("plan-\(UUID().uuidString)")
        let config = CoreConfig(edgeUrl: "https://edge.invalid", dataDir: dir.path, deviceId: "ios-test",
                                deviceName: "Test", platform: "ios", appVersion: "0")
        let client = try CoreClient(config: config, credentials: .demo(options: AppModel.demoOptions()),
                                    listener: SilentListener())
        XCTAssertNil(client.planTracker(chatId: "no-such-chat"))
        let chats = client.workspace().front.recent.map(\.id)
        XCTAssertFalse(chats.isEmpty)
        for chat in chats {
            let tracker = try XCTUnwrap(client.planTracker(chatId: chat))
            if tracker.view() == nil { XCTAssertFalse(try tracker.build(), "nothing to build") }
        }
        client.shutdown()
        try? FileManager.default.removeItem(at: dir)
    }

    /// The demo's veil chat ends on a checklist with one step left.
    @MainActor
    func testADemoChecklistOpensAsASheet() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("plan-\(UUID().uuidString)")
        let config = CoreConfig(edgeUrl: "https://edge.invalid", dataDir: dir.path, deviceId: "ios-test",
                                deviceName: "Test", platform: "ios", appVersion: "0")
        let client = try CoreClient(config: config, credentials: .demo(options: AppModel.demoOptions()),
                                    listener: SilentListener())
        let tracker = try XCTUnwrap(client.planTracker(chatId: "chat-veil"))
        let plan = try XCTUnwrap(tracker.view())
        XCTAssertEqual(plan.title, "Plan 2/3")
        XCTAssertEqual(plan.steps.filter(\.current).count, 1)
        XCTAssertFalse(plan.canBuild, "a bare checklist has no write-up to build")
        let sheet = PlanViewController(tracker: tracker, chatId: "chat-veil", app: AppModel())
        sheet.loadViewIfNeeded()
        client.shutdown()
        try? FileManager.default.removeItem(at: dir)
    }

    /// One row holds every pill: a written plan gets its own pill, but the
    /// step count is the todos pill's whenever that one shows.
    func testThePlanPillNeverRepeatsTheTodosPill() {
        XCTAssertEqual(PillRow.planTitle(view(canBuild: false), todosShown: true), "Plan")
        XCTAssertEqual(PillRow.planTitle(view(canBuild: true), todosShown: true), "Plan · Ready to build")
        XCTAssertEqual(PillRow.planTitle(view(canBuild: false), todosShown: false), "Plan 1/3")
        var bare = view(canBuild: false)
        bare.markdown = nil
        XCTAssertNil(PillRow.planTitle(bare, todosShown: true), "a bare checklist is the todos pill alone")
        XCTAssertNil(PillRow.planTitle(bare, todosShown: false))
    }

    @MainActor
    func testTheChecklistMarksDoneAndCurrentSteps() {
        let list = PlanChecklist(steps: view(canBuild: false).steps)
        let values = list.arrangedSubviews.map(\.accessibilityValue)
        XCTAssertEqual(values, ["Done", "In progress", "To do"])
    }

    func testTheWriteUpRendersHeadingsBulletsAndInlineCode() {
        let text = PlanProse.attributed("# Ship it\n\n- read `main.rs`\n- **fix** it\n```\nlet x = 1\n```").string
        XCTAssertEqual(text, "Ship it\n\n•  read main.rs\n•  fix it\nlet x = 1")
    }

    private func view(canBuild: Bool) -> PlanView {
        PlanView(title: "Plan 1/3", progress: "1 of 3 done", markdown: "# Ship it", steps: [
            PlanStepView(text: "read", done: true, current: false),
            PlanStepView(text: "fix", done: false, current: true),
            PlanStepView(text: "ship", done: false, current: false),
        ], canBuild: canBuild)
    }
}

private final class SilentListener: ClientListener, @unchecked Sendable {
    func onEvent(event: ClientEvent) {}
}
