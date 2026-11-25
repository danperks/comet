// The phone's Agents: the routes into the Agent screen, the row glyphs, and
// the follow's retry pacing. Status, Board and filtering rules are the
// core's and are tested in Rust (crates/client/src/agents.rs).

import UIKit
import XCTest
@testable import Zeron

final class AgentsTests: XCTestCase {
    func testRoutesNameTheirSegment() {
        // The Needs-you list is gone: its old route opens the Board.
        XCTAssertNil(AgentViewController.Segment(name: "needs"))
        XCTAssertEqual(AgentViewController.Segment.allCases.map(\.title), ["Board", "Memory", "Settings"])
        XCTAssertEqual(AgentViewController.Segment(name: "board"), .board)
        XCTAssertEqual(AgentViewController.Segment(name: "memory"), .memory)
        XCTAssertEqual(AgentViewController.Segment(name: "settings"), .settings)
        XCTAssertNil(AgentViewController.Segment(name: "ledger"))
    }

    func testAnAskCardsButtonsNameThePromptAndTheAnswer() {
        XCTAssertEqual(AgentPromptAction("agent-answer:q-1\nMerge: now"), .answer(itemId: "q-1", answer: "Merge: now"))
        XCTAssertEqual(AgentPromptAction("agent-answer-other:q-1"), .other(itemId: "q-1"))
        // Other rows' actions, and ones that name nothing, are not answers.
        XCTAssertNil(AgentPromptAction("resend:agent-answer:q-1\nMerge"))
        XCTAssertNil(AgentPromptAction("sign-in"))
        XCTAssertNil(AgentPromptAction("agent-answer:q-1"))
        XCTAssertNil(AgentPromptAction("agent-answer:\nMerge"))
        XCTAssertNil(AgentPromptAction("agent-answer-other:"))
    }

    @MainActor
    func testRowGlyphsFollowTheStatus() {
        XCTAssertEqual(AgentCell.glyph(.working), .spinner)
        XCTAssertEqual(AgentCell.glyph(.needsYou), .dot(StatusTone.input))
        XCTAssertEqual(AgentCell.glyph(.unread), .check(StatusTone.done))
        XCTAssertEqual(AgentCell.glyph(.idle), StatusGlyph.Kind.none)
        XCTAssertEqual(AgentCell.glyph(.paused), StatusGlyph.Kind.none)
    }

    /// The rename alert saves a trimmed name, and nothing when the field is
    /// blank or still says what the Agent is called. The core's refusal of
    /// a name an Agent may not have is shown in its own words.
    func testARenameSavesATrimmedNameAndOnlyAChange() {
        XCTAssertEqual(AgentRename.proposal("  Ship It \n", current: "Release Train"), "Ship It")
        XCTAssertNil(AgentRename.proposal(" Release Train ", current: "Release Train"))
        XCTAssertNil(AgentRename.proposal("   ", current: "Release Train"))
        XCTAssertNil(AgentRename.proposal(nil, current: "Release Train"))
        XCTAssertEqual(
            AgentRename.failure(CoreError.InvalidArgument(message: "name is longer than 60 characters")),
            "Couldn\u{2019}t rename: name is longer than 60 characters"
        )
        XCTAssertEqual(AgentRename.failure(CoreError.Closed), "Couldn\u{2019}t rename the Agent.")
    }

    func testAHostWithoutTheRpcsIsAskedAgainOnceAMinute() {
        XCTAssertEqual(AgentDetailFollow.retryDelay(after: RelayError.rpc("unknown method: AgentDetail"), attempt: 1), .seconds(60))
        XCTAssertEqual(AgentDetailFollow.retryDelay(after: RelayError.hostOffline, attempt: 1), .seconds(4))
        XCTAssertEqual(AgentDetailFollow.retryDelay(after: nil, attempt: 9), .seconds(30))
    }
}
