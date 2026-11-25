import XCTest
@testable import Zeron

final class DuoPaneTests: XCTestCase {
    func testBothClosedIsAllowedAndBothOpenIsNot() {
        var machine = DuoPaneMachine(pane: .none)
        machine.openSessions()
        XCTAssertEqual(machine.pane, .sessions)
        machine.openChatPane()
        XCTAssertEqual(machine.pane, .chatPane)
        machine.openSessions()
        XCTAssertEqual(machine.pane, .sessions)
        machine.closeSessions()
        XCTAssertEqual(machine.pane, .none)
    }

    func testCloseIsANoOpForTheOtherPane() {
        var machine = DuoPaneMachine(pane: .sessions)
        machine.closeChatPane()
        XCTAssertEqual(machine.pane, .sessions)
        machine = DuoPaneMachine(pane: .chatPane)
        machine.closeSessions()
        XCTAssertEqual(machine.pane, .chatPane)
    }

    func testTogglesMatchTheButtons() {
        var machine = DuoPaneMachine(pane: .sessions)
        machine.toggleSessions()
        XCTAssertEqual(machine.pane, .none)
        machine.toggleSessions()
        XCTAssertEqual(machine.pane, .sessions)
        machine.toggleChatPane()
        XCTAssertEqual(machine.pane, .chatPane)
        machine.toggleChatPane()
        XCTAssertEqual(machine.pane, .none)
    }

    func testLeadingEdgeOpensSessionsAndClosesTheChatPane() {
        let closed = DuoPaneMachine(pane: .none)
        XCTAssertEqual(DuoPaneGesture.resolve(machine: closed, edge: .leading, horizontal: 80), .sessions)
        let right = DuoPaneMachine(pane: .chatPane)
        XCTAssertEqual(DuoPaneGesture.resolve(machine: right, edge: .leading, horizontal: 80), .sessions)
        XCTAssertNil(DuoPaneGesture.resolve(machine: closed, edge: .leading, horizontal: 10))
    }

    func testLeadingEdgeLeftwardsClosesSessionsOnly() {
        let open = DuoPaneMachine(pane: .sessions)
        XCTAssertEqual(DuoPaneGesture.resolve(machine: open, edge: .leading, horizontal: -80), DuoPane.none)
        let closed = DuoPaneMachine(pane: .none)
        XCTAssertNil(DuoPaneGesture.resolve(machine: closed, edge: .leading, horizontal: -80))
        let right = DuoPaneMachine(pane: .chatPane)
        XCTAssertNil(DuoPaneGesture.resolve(machine: right, edge: .leading, horizontal: -80))
    }

    func testTouchesOutsideTheChatColumnAreRejected() {
        let chat = CGRect(x: 320, y: 0, width: 420, height: 800)
        XCTAssertFalse(DuoPaneGesture.accepts(point: CGPoint(x: 40, y: 200), chatColumn: chat), "sessions column")
        XCTAssertFalse(DuoPaneGesture.accepts(point: CGPoint(x: 800, y: 200), chatColumn: chat), "inspector or Duo bar")
        XCTAssertTrue(DuoPaneGesture.accepts(point: CGPoint(x: 400, y: 200), chatColumn: chat))
        XCTAssertEqual(DuoPaneGesture.zone(x: 400 - chat.minX, width: chat.width), .leading)
    }

    func testThirdsOwnTheGestureAndTheMiddleDoesNot() {
        XCTAssertEqual(DuoPaneGesture.zone(x: 10, width: 300), .leading)
        XCTAssertEqual(DuoPaneGesture.zone(x: 99, width: 300), .leading)
        XCTAssertNil(DuoPaneGesture.zone(x: 150, width: 300))
        XCTAssertEqual(DuoPaneGesture.zone(x: 201, width: 300), .trailing)
        XCTAssertEqual(DuoPaneGesture.zone(x: 290, width: 300), .trailing)
    }

    func testOnlyClearlyHorizontalDragsWinOverScrolling() {
        XCTAssertTrue(DuoPaneGesture.isClearlyHorizontal(dx: 40, dy: 10))
        XCTAssertFalse(DuoPaneGesture.isClearlyHorizontal(dx: 20, dy: 20))
        XCTAssertFalse(DuoPaneGesture.isClearlyHorizontal(dx: 10, dy: 40))
    }

    func testTrailingEdgeOpensTheChatPaneAndClosesSessions() {
        let open = DuoPaneMachine(pane: .sessions)
        XCTAssertEqual(DuoPaneGesture.resolve(machine: open, edge: .trailing, horizontal: -90), .chatPane)
        let right = DuoPaneMachine(pane: .chatPane)
        XCTAssertEqual(DuoPaneGesture.resolve(machine: right, edge: .trailing, horizontal: 90), DuoPane.none)
        XCTAssertNil(DuoPaneGesture.resolve(machine: open, edge: .trailing, horizontal: 90))
    }
}
