// Conversation links in the desktop's grammar (crates/ui/src/links.rs); the
// cases mirror its tests so a link copied on the Mac opens on the phone.

import XCTest
@testable import Zeron

final class ZeronDeepLinkTests: XCTestCase {
    func testTheDesktopsLinkParses() {
        let link = ZeronDeepLink.parse(URL(string: "zeron://open/chat/chat-1?workspace=3f2a9c0d1e4b5a67")!)
        XCTAssertEqual(link, .init(chatId: "chat-1", workspace: "3f2a9c0d1e4b5a67"))
    }

    /// links.rs `zeron_link_round_trips_reserved_characters`.
    func testReservedCharactersRoundTrip() throws {
        let url = try XCTUnwrap(ZeronDeepLink.url(chatId: "chat/with space", workspace: "workspace:one"))
        XCTAssertEqual(url.absoluteString, "zeron://open/chat/chat%2Fwith%20space?workspace=workspace%3Aone")
        XCTAssertEqual(ZeronDeepLink.parse(url), .init(chatId: "chat/with space", workspace: "workspace:one"))
    }

    /// links.rs `in_app_chat_links_accept_the_agent_form_and_a_deep_link`.
    func testAgentChatLinksResolveToAChatId() {
        let agent = URL(string: "zeron-chat:7bf74a12-ddeb-4e57-8409-9208a83e4017")!
        XCTAssertEqual(ZeronDeepLink.inAppChatId(agent), "7bf74a12-ddeb-4e57-8409-9208a83e4017")
        XCTAssertEqual(ZeronDeepLink.inAppChatId(URL(string: "ZERON-CHAT:c_1")!), "c_1")
        XCTAssertEqual(ZeronDeepLink.inAppChatId(URL(string: "zeron://open/chat/01JABC")!), "01JABC")
        for raw in ["zeron-chat:", "zeron-chat:a/b", "zeron-chat:a%20b", "zeron-chat:id?workspace=x", "zeron-chat:id#frag", "https://example.com", "zeron://open/subagent/c1"] {
            XCTAssertNil(URL(string: raw).flatMap(ZeronDeepLink.inAppChatId), raw)
        }
    }

    func testThePhoneAcceptsALinkWithoutALocator() throws {
        let url = try XCTUnwrap(ZeronDeepLink.url(chatId: "01JABC"))
        XCTAssertEqual(url.absoluteString, "zeron://open/chat/01JABC")
        XCTAssertEqual(ZeronDeepLink.parse(url), .init(chatId: "01JABC", workspace: nil))
    }

    /// links.rs `malformed_or_foreign_links_are_rejected`, plus WorkOS's
    /// callback, which shares the scheme.
    func testMalformedForeignAndCallbackLinksAreRejected() {
        for raw in [
            "https://example.com",
            "zeron://callback?code=abc",
            "zeron://open/chat/",
            "zeron://open/chat/?workspace=x",
            "zeron://open/chat/a/b",
            "zeron://open/space/abc",
        ] {
            XCTAssertNil(URL(string: raw).flatMap(ZeronDeepLink.parse), raw)
        }
        // URL(string:) would re-escape the stray `%`; take the raw bytes as a
        // link handed over verbatim would carry them.
        if let bad = URL(string: "zeron://open/chat/%GG?workspace=x", encodingInvalidCharacters: false) {
            XCTAssertNil(ZeronDeepLink.parse(bad), "an invalid escape is not an id")
        }
        XCTAssertNil(ZeronDeepLink.url(chatId: ""))
    }

    @MainActor
    func testTheRouterHoldsALinkUntilTheChatIsKnown() {
        let router = DeepLinkRouter()
        XCTAssertFalse(router.open(URL(string: "zeron://callback?code=abc")!))
        XCTAssertNil(router.pendingChatId)

        XCTAssertTrue(router.open(URL(string: "zeron://open/chat/chat-1")!))
        XCTAssertNil(router.take(ifKnown: { _ in false }), "not synced yet: keep waiting")
        XCTAssertEqual(router.pendingChatId, "chat-1")
        XCTAssertEqual(router.take(ifKnown: { $0 == "chat-1" }), "chat-1")
        XCTAssertNil(router.pendingChatId, "a link opens once")
    }
}
