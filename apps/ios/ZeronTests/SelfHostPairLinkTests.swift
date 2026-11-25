// `zeron://pair` links opened from outside the app route to the self-hosted
// sign-in, and leave conversation links and the WorkOS callback alone.

import XCTest
@testable import Zeron

final class SelfHostPairLinkTests: XCTestCase {
    private let pair = URL(string: "zeron://pair?v=1&origin=http%3A%2F%2F192.168.1.20%3A8787")!

    func testThePairingQRCarriesItsOrigin() {
        XCTAssertTrue(SelfHostPairLink.isPairLink(pair))
        XCTAssertEqual(SelfHostPairLink.origin(pair)?.absoluteString, "http://192.168.1.20:8787")
    }

    func testAPairLinkWithoutAnOriginIsStillOurs() {
        let bare = URL(string: "zeron://pair?v=1")!
        XCTAssertTrue(SelfHostPairLink.isPairLink(bare))
        XCTAssertNil(SelfHostPairLink.origin(bare))
    }

    func testOtherLinksAreNotPairLinks() {
        for raw in [
            "zeron://open/chat/chat-1",
            "zeron://callback?code=abc",
            "http://192.168.1.20:8787/pair?v=1&token=cmt_pair_abc",
            "https://example.com/pair?origin=https%3A%2F%2Fevil.example",
        ] {
            let url = URL(string: raw)!
            XCTAssertFalse(SelfHostPairLink.isPairLink(url), raw)
            XCTAssertNil(SelfHostPairLink.origin(url), raw)
        }
    }

    @MainActor
    func testTheRouterTakesPairLinksWithoutHoldingAChat() {
        let router = DeepLinkRouter()
        XCTAssertTrue(router.open(pair))
        XCTAssertNil(router.pendingChatId)
        XCTAssertFalse(router.open(URL(string: "zeron://callback?code=abc")!))
        XCTAssertTrue(router.open(URL(string: "zeron://open/chat/chat-1")!))
        XCTAssertEqual(router.pendingChatId, "chat-1")
    }
}
