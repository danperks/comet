import UIKit
import XCTest
@testable import Zeron

@MainActor
final class ReorderAgentsTests: XCTestCase {
    private func makeAgent(id: String, name: String, device: String? = "MacBook Pro") -> AgentRowVM {
        AgentRowVM(AgentRowView(
            id: id,
            name: name,
            icon: nil,
            tint: nil,
            glyph: .initial(letter: String(name.prefix(1))),
            tintRgb: nil,
            deviceId: "dev-\(id)",
            deviceName: device,
            deviceOnline: true,
            chatId: "chat-\(id)",
            spaceIds: [],
            projectNames: [],
            state: .active,
            autonomy: .pragmatic,
            width: 3,
            attemptsPerTask: 3,
            openQuestions: 0,
            status: .idle,
            statusLabel: "Idle",
            workingWorkers: 0,
            workerCount: 0,
            harness: nil,
            modelLabel: nil,
            home: nil,
            lastActivityMs: 0,
            timeLabel: "",
            unseen: false
        ))
    }

    private func load(_ vc: ReorderAgentsViewController) {
        vc.loadViewIfNeeded()
        vc.view.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        vc.tableView.layoutIfNeeded()
    }

    func testMovingRowsEnablesAndDisablesSaveAndInvokesOnSaveWithExactOrder() {
        var saved: [[String]] = []
        let agents = [
            makeAgent(id: "a", name: "Alpha"),
            makeAgent(id: "b", name: "Beta"),
            makeAgent(id: "c", name: "Gamma"),
        ]
        let vc = ReorderAgentsViewController(agents: agents) { ids in
            saved.append(ids)
        }
        load(vc)

        XCTAssertTrue(vc.tableView.isEditing)
        XCTAssertEqual(vc.tableView.accessibilityIdentifier, "reorder-agents-sheet")
        XCTAssertEqual(vc.navigationItem.leftBarButtonItem?.accessibilityIdentifier, "reorder-agents-cancel")
        XCTAssertEqual(vc.navigationItem.rightBarButtonItem?.accessibilityIdentifier, "reorder-agents-save")
        XCTAssertEqual(vc.navigationItem.rightBarButtonItem?.isEnabled, false)
        XCTAssertEqual(vc.tableView(vc.tableView, editingStyleForRowAt: IndexPath(row: 0, section: 0)), .none)
        XCTAssertFalse(vc.tableView(vc.tableView, shouldIndentWhileEditingRowAt: IndexPath(row: 0, section: 0)))
        XCTAssertTrue(vc.tableView(vc.tableView, canMoveRowAt: IndexPath(row: 0, section: 0)))

        // Move Gamma (row 2) to top (row 0) -> Save enables.
        vc.tableView(vc.tableView, moveRowAt: IndexPath(row: 2, section: 0), to: IndexPath(row: 0, section: 0))
        XCTAssertEqual(vc.items.map(\.id), ["c", "a", "b"])
        XCTAssertEqual(vc.navigationItem.rightBarButtonItem?.isEnabled, true)

        // Move Gamma back to row 2 -> original order restored, Save disables.
        vc.tableView(vc.tableView, moveRowAt: IndexPath(row: 0, section: 0), to: IndexPath(row: 2, section: 0))
        XCTAssertEqual(vc.items.map(\.id), ["a", "b", "c"])
        XCTAssertEqual(vc.navigationItem.rightBarButtonItem?.isEnabled, false)

        // Move Beta (row 1) to row 0 and save.
        vc.tableView(vc.tableView, moveRowAt: IndexPath(row: 1, section: 0), to: IndexPath(row: 0, section: 0))
        XCTAssertEqual(vc.navigationItem.rightBarButtonItem?.isEnabled, true)
        vc.saveTapped()
        XCTAssertEqual(saved, [["b", "a", "c"]])
    }

    func testCancelDoesNotInvokeOnSave() {
        var saved: [[String]] = []
        let agents = [
            makeAgent(id: "a", name: "Alpha"),
            makeAgent(id: "b", name: "Beta"),
        ]
        let vc = ReorderAgentsViewController(agents: agents) { ids in
            saved.append(ids)
        }
        load(vc)

        vc.tableView(vc.tableView, moveRowAt: IndexPath(row: 1, section: 0), to: IndexPath(row: 0, section: 0))
        XCTAssertEqual(vc.navigationItem.rightBarButtonItem?.isEnabled, true)
        vc.cancelTapped()
        XCTAssertTrue(saved.isEmpty)
    }

    func testVoiceOverMoveUpAndMoveDownActionsReorderItems() {
        let agents = [
            makeAgent(id: "a", name: "Alpha"),
            makeAgent(id: "b", name: "Beta"),
            makeAgent(id: "c", name: "Gamma"),
        ]
        let vc = ReorderAgentsViewController(agents: agents) { _ in }
        load(vc)

        let firstCell = vc.tableView(vc.tableView, cellForRowAt: IndexPath(row: 0, section: 0))
        XCTAssertEqual(firstCell.accessibilityIdentifier, "reorder-agent-a")
        XCTAssertEqual(firstCell.accessibilityCustomActions?.map(\.name), ["Move Down"])

        let middleCell = vc.tableView(vc.tableView, cellForRowAt: IndexPath(row: 1, section: 0))
        XCTAssertEqual(middleCell.accessibilityIdentifier, "reorder-agent-b")
        XCTAssertEqual(middleCell.accessibilityCustomActions?.map(\.name), ["Move Up", "Move Down"])

        let lastCell = vc.tableView(vc.tableView, cellForRowAt: IndexPath(row: 2, section: 0))
        XCTAssertEqual(lastCell.accessibilityIdentifier, "reorder-agent-c")
        XCTAssertEqual(lastCell.accessibilityCustomActions?.map(\.name), ["Move Up"])

        // Invoke "Move Up" on Gamma (index 2 -> 1).
        let moveUp = lastCell.accessibilityCustomActions?.first { $0.name == "Move Up" }
        XCTAssertNotNil(moveUp)
        XCTAssertEqual(moveUp?.actionHandler?(moveUp!), true)
        XCTAssertEqual(vc.items.map(\.id), ["a", "c", "b"])
        XCTAssertEqual(vc.navigationItem.rightBarButtonItem?.isEnabled, true)

        // Invoke "Move Down" on Alpha (index 0 -> 1).
        let moveDown = firstCell.accessibilityCustomActions?.first { $0.name == "Move Down" }
        XCTAssertNotNil(moveDown)
        XCTAssertEqual(moveDown?.actionHandler?(moveDown!), true)
        XCTAssertEqual(vc.items.map(\.id), ["c", "a", "b"])
    }

    func testAgentsHeaderMenuIncludesReorderEnabledForTwoPlusAndDisabledForOne() throws {
        let app = AppModel()
        XCTAssertTrue(app.start(.demo(options: DemoOptions(
            fixture: .standard,
            transcriptScale: .normal,
            streamSpeed: .fast,
            longReply: false
        ))))
        defer { app.signOutLocally() }

        let vc = SessionsViewController(app: app)
        vc.loadViewIfNeeded()

        // Demo seeds 3 agents -> "Reorder…" should be present and enabled.
        XCTAssertGreaterThanOrEqual(app.agents.count, 2)
        let menuMany = try XCTUnwrap(vc.headerMenu(AgentsHome.sectionId))
        let reorderMany = try XCTUnwrap(menuMany.children.compactMap { $0 as? UIAction }.first { $0.title == "Reorder…" })
        XCTAssertFalse(reorderMany.attributes.contains(.disabled))

        // End-to-end reorder via AppModel updates app.agents order immediately.
        let original = app.agents.map(\.id)
        let reversed = Array(original.reversed())
        app.reorderAgents(reversed)
        app.workspaceDidChange()
        XCTAssertEqual(app.agents.map(\.id), reversed)

        // Archive all but one agent -> "Reorder…" should be disabled.
        for agent in app.agents.dropFirst() {
            try app.client?.archiveSession(chatId: agent.chatId)
        }
        app.workspaceDidChange()
        XCTAssertEqual(app.agents.count, 1)

        let menuOne = try XCTUnwrap(vc.headerMenu(AgentsHome.sectionId))
        let reorderOne = try XCTUnwrap(menuOne.children.compactMap { $0 as? UIAction }.first { $0.title == "Reorder…" })
        XCTAssertTrue(reorderOne.attributes.contains(.disabled))
    }
}
