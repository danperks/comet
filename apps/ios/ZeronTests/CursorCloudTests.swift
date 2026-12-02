// Cursor Cloud on the phone: which sessions are Cursor's (no host behind
// them), and the bot rows the Sessions page lists.

import XCTest
@testable import Zeron

@MainActor
final class CursorCloudTests: XCTestCase {
    func testCursorSessionsAreToldByTheirIds() {
        XCTAssertTrue(CursorCloud.isSession("cursor-agent:k1:bc-123", row: nil))
        XCTAssertTrue(CursorCloud.isSession("cursor-bot:k1:42", row: nil))
        XCTAssertFalse(CursorCloud.isSession("01J8Z", row: nil))
        XCTAssertTrue(CursorCloud.isSession("01J8Z", row: row(url: nil)), "a row the core marks Cursor is one")
        XCTAssertTrue(CursorCloud.isBot("cursor-bot:k1:42"))
        XCTAssertFalse(CursorCloud.isBot("cursor-agent:k1:bc-123"))
    }

    func testOnlyAnHTTPSLinkOpens() {
        XCTAssertNil(CursorCloud.url(nil))
        XCTAssertEqual(CursorCloud.url(row(url: "https://cursor.com/agents/bc-1")), URL(string: "https://cursor.com/agents/bc-1"))
        XCTAssertNil(CursorCloud.url(row(url: "javascript:alert(1)")))
        XCTAssertNil(CursorCloud.url(row(url: nil)))
    }

    /// A Cursor Cloud agent's chat row, as the core lists it.
    private func row(url: String?) -> SessionRow {
        SessionRow(
            id: "cursor-agent:k1:bc-1", revision: 1, title: "Fix", hasTitle: true, preview: nil, activity: nil,
            project: nil, deviceId: "cursor-cloud:k1", deviceName: nil, deviceOnline: true,
            isCloud: false, harness: nil, harnessLabel: nil, model: nil, modelLabel: nil,
            reasoning: nil, branch: nil, cwd: nil, indicator: .idle, hostIndicator: .idle,
            workingSinceMs: nil, lastActivityMs: 0, timeLabel: "now", createdAtMs: 0,
            unseen: false, archived: false, pinned: false, sectionId: nil, pullRequest: nil,
            sendState: nil, parentChatId: nil, delegated: false, waitingOn: [],
            waitingSinceMs: nil, childAsks: false, roomGen: 2,
            sleepUntilMs: nil, wokeAtMs: nil, waitsOnProcess: false,
            provider: "cursor-cloud", cursorUrl: url, isCursorCloud: true
        )
    }

    func testABotRowCarriesItsAccount() {
        let bot = BotRow(
            id: "cursor-bot:k1:42", name: "Triage", description: nil, provider: "cursor-grokbot",
            deviceId: "cursor-cloud:k1", accountSlot: "k1", accountEmail: "dan@example.com",
            botSessionId: "42", status: "running", createdAtMs: 1, updatedAtMs: 2
        )
        XCTAssertEqual(bot.id, "cursor-bot:\(bot.accountSlot):\(bot.botSessionId)")
        XCTAssertTrue(CursorCloud.isSession(bot.id, row: nil))
    }

    func testTheNewBotRowIsNotABot() {
        XCTAssertFalse(BotsHome.newRowId.hasPrefix("cursor-bot:"))
        let row = BotRowVM(id: BotsHome.newRowId, name: "New Grok Bot", status: "", running: false, account: nil, isNewRow: true)
        XCTAssertTrue(row.isNewRow)
    }
}
