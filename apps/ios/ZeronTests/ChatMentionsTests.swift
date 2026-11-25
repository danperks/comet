// Chat mentions on the phone: the same links crates/proto/src/chat_mentions.rs
// writes, so desktop and agent read a phone-sent mention identically.

import XCTest
@testable import Zeron

final class ChatMentionsTests: XCTestCase {
    /// chat_mentions.rs `links_round_trip_through_markdown`.
    func testLinksMatchTheDesktop() {
        XCTAssertEqual(
            ChatMentions.link(id: "01J8Z", title: "Ship the [beta] release"),
            "[Ship the \\[beta\\] release](zeron-chat:01J8Z)"
        )
    }

    /// chat_mentions.rs `titles_are_flattened_and_capped`.
    func testTitlesAreFlattenedAndCapped() {
        XCTAssertEqual(ChatMentions.title("  spaced \n out  "), "spaced out")
        XCTAssertEqual(ChatMentions.title("   "), ChatMentions.untitled)
        let long = ChatMentions.title(String(repeating: "word ", count: 40))
        XCTAssertLessThanOrEqual(long.count, ChatMentions.titleMax + 1)
        XCTAssertTrue(long.hasSuffix("word…"), long)
        XCTAssertEqual(ChatMentions.title(String(repeating: "x", count: 200)).count, ChatMentions.titleMax + 1)
    }

    func testDraftTokensExpandToLinksOnSend() {
        var index = MentionIndex()
        let beta = ChatMentionCandidate(id: "c1", title: "Ship the beta", detail: "zeron · 2h")
        let other = ChatMentionCandidate(id: "c2", title: "Ship the beta", detail: "Home · 1d")
        let first = index.token(for: beta)
        let second = index.token(for: other)
        XCTAssertEqual(first, "@Ship the beta")
        XCTAssertEqual(second, "@Ship the beta (2)")
        XCTAssertEqual(
            index.encode("Compare \(first) with \(second)"),
            "Compare [Ship the beta](zeron-chat:c1) with [Ship the beta](zeron-chat:c2)"
        )
        index.reset()
        XCTAssertTrue(index.allTokens.isEmpty)
    }
}
