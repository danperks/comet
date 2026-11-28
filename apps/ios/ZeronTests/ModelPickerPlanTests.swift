import XCTest
@testable import Zeron

/// The model picker mid-turn: every provider stays pickable on a host that
/// parks picks for the next turn; the pick is shown and withdrawable; older
/// hosts keep the old note.
final class ModelPickerPlanTests: XCTestCase {
    private let claude = ModelPickerPlan.Pick(harness: "claude-code", model: "sonnet")
    private let cursor = ModelPickerPlan.Pick(harness: "cursor", model: "fable-5.1")
    private let offered = ["claude-code", "cursor", "codex"]

    private func plan(
        pending: ModelPickerPlan.Pick? = nil,
        pendingLabel: String? = nil,
        switches: Bool = true,
        parks: Bool = true,
        running: Bool = false,
        sending: Bool = false
    ) -> ModelPickerPlan {
        ModelPickerPlan.make(
            current: claude, currentLabel: "Claude Code", pending: pending, pendingLabel: pendingLabel,
            offered: offered, hostSwitchesProviders: switches, hostParksPicks: parks,
            turnRunning: running, sendPending: sending
        )
    }

    func testBetweenTurnsEveryProviderIsOfferedAndAPickAppliesNow() {
        let p = plan()
        XCTAssertEqual(p.effect, .now)
        XCTAssertEqual(p.providers, ["claude-code", "cursor", "codex"], "current provider first")
        XCTAssertNil(p.note)
        XCTAssertEqual(p.ticked, claude)
        XCTAssertEqual(p.outcome(of: cursor, current: claude), .apply(cursor))
    }

    func testMidTurnOnAParkingHostEveryProviderIsOfferedAndAPickIsParked() {
        let p = plan(running: true)
        XCTAssertEqual(p.effect, .nextTurn)
        XCTAssertEqual(p.providers, ["claude-code", "cursor", "codex"])
        XCTAssertEqual(p.note, "Picks apply on your next message; this turn keeps running on Claude Code.")
        XCTAssertEqual(p.outcome(of: cursor, current: claude), .park(cursor))
        // A model change on the running provider waits too.
        let opus = ModelPickerPlan.Pick(harness: "claude-code", model: "opus")
        XCTAssertEqual(p.outcome(of: opus, current: claude), .park(opus))
    }

    func testASendOnItsWayCountsAsMidTurn() {
        XCTAssertEqual(plan(sending: true).effect, .nextTurn)
        XCTAssertEqual(plan(parks: false, sending: true).effect, .lockedToProvider)
    }

    func testAParkedPickIsTickedAndNamedAndRePickingTheCurrentWithdrawsIt() {
        let label = ModelPickerPlan.pendingLabel(providerLabel: "Cursor", modelLabel: "Claude Fable 5.1")
        let p = plan(pending: cursor, pendingLabel: label, running: true)
        XCTAssertEqual(p.ticked, cursor, "the parked pick is what's ticked")
        XCTAssertEqual(p.note, "Switches to Cursor · Claude Fable 5.1 on your next message.")
        XCTAssertEqual(p.outcome(of: claude, current: claude), .withdraw)
        XCTAssertEqual(p.outcome(of: cursor, current: claude), .park(cursor))
        XCTAssertEqual(ModelPickerPlan.pendingChipTitle(modelLabel: "Claude Fable 5.1"), "Next: Claude Fable 5.1")
    }

    func testAParkedPickStaysVisibleBetweenTurnsUntilTheNextMessage() {
        // The host applies the pick as the next turn starts, not when the
        // last one ends: the chip and the note still say so.
        let p = plan(pending: cursor, pendingLabel: "Cursor · Claude Fable 5.1")
        XCTAssertEqual(p.effect, .now)
        XCTAssertEqual(p.ticked, cursor)
        XCTAssertEqual(p.note, "Switches to Cursor · Claude Fable 5.1 on your next message.")
        // A pick now applies at once (and the client clears the parked one).
        XCTAssertEqual(p.outcome(of: claude, current: claude), .apply(claude))
    }

    func testAnOlderHostKeepsTheCurrentProviderAndTheOldNoteMidTurn() {
        let p = plan(parks: false, running: true)
        XCTAssertEqual(p.effect, .lockedToProvider)
        XCTAssertEqual(p.providers, ["claude-code"])
        XCTAssertEqual(p.note, "You can switch provider when this turn ends.")
        // Between turns it switches as before.
        XCTAssertEqual(plan(parks: false).providers, offered)
    }

    func testAHostThatNeverSwitchesSaysSo() {
        let p = plan(switches: false, parks: false)
        XCTAssertEqual(p.effect, .noProviderSwitch)
        XCTAssertEqual(p.providers, ["claude-code"])
        XCTAssertEqual(p.note, "This computer needs a newer Zeron to switch provider.")
    }

    func testOtherProvidersTabsExplainTheHandoff() {
        XCTAssertEqual(plan().footer(for: "Cursor"), "Your next message continues this chat with Cursor.")
    }
}
