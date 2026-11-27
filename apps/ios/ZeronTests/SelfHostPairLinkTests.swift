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

    func testAV2LinkCarriesItsCodeAndPin() {
        let v2 = URL(string: "zeron://pair?v=2&origin=http%3A%2F%2F192.168.1.20%3A8787&code=ABCD&pin=0123456789abcdef")!
        XCTAssertTrue(SelfHostPairLink.isPairLink(v2))
        XCTAssertEqual(SelfHostPairLink.link(v2), .init(origin: URL(string: "http://192.168.1.20:8787")!, code: "ABCD", pin: "0123456789abcdef"))
        XCTAssertNil(SelfHostPairLink.link(URL(string: "zeron://callback?code=abc")!))
    }

    func testWhatOpeningALinkDoes() {
        let edge = "http://192.168.1.20:8787"
        let v1 = SelfHostPairLink.link(pair)
        let v2 = SelfHostPairLink.link(URL(string: "zeron://pair?v=2&origin=http%3A%2F%2F192.168.1.20%3A8787&code=ABCD&pin=P")!)
        let dev = Credentials.dev(userId: "local", orgId: "local")
        let key = Credentials.deviceKey(userId: "local", orgId: "local", deviceId: "dk-1", privateKeyPkcs8B64: "k", edgePin: "P")
        func action(_ link: SelfHost.PairLink?, _ stored: Credentials?, _ active: String?) -> SelfHostPairLink.Action {
            SelfHostPairLink.action(for: link, signedIn: stored != nil, stored: stored, activeEdge: active)
        }

        XCTAssertEqual(action(nil, nil, nil), .malformed)
        XCTAssertEqual(action(v1, nil, nil), .connect)
        XCTAssertEqual(action(v2, nil, nil), .connect)
        // Same server: a v2 code upgrades `.dev` in place; nothing else changes.
        XCTAssertEqual(action(v2, dev, edge), .upgrade)
        XCTAssertEqual(action(v1, dev, edge), .alreadyThere)
        XCTAssertEqual(action(v2, key, edge), .alreadyThere)
        // Another server (or a Zeron account) is never switched by a link.
        XCTAssertEqual(action(v2, dev, "http://other:8787"), .signedInElsewhere)
        XCTAssertEqual(action(v2, dev, nil), .signedInElsewhere)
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
