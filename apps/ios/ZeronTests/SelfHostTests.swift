// Self-hosted sign-in: what the URL field and the QR scanner accept, and
// which `/health` answers count as a self-hosted edge.

import XCTest
@testable import Zeron

final class SelfHostTests: XCTestCase {
    private func origin(_ raw: String) -> String? { SelfHost.normalize(raw)?.absoluteString }

    func testTypedAddressesNormalizeToAnOrigin() {
        XCTAssertEqual(origin(" http://192.168.1.20:8787/ "), "http://192.168.1.20:8787")
        XCTAssertEqual(origin("https://Zeron.Example.com/some/path?q=1"), "https://zeron.example.com")
        XCTAssertEqual(origin("192.168.1.20:8787"), "http://192.168.1.20:8787")
        XCTAssertEqual(origin("mac.local:8787"), "http://mac.local:8787")
        XCTAssertEqual(origin("homeserver:8787"), "http://homeserver:8787")
        XCTAssertEqual(origin("zeron.tailnet.ts.net"), "https://zeron.tailnet.ts.net")
    }

    func testJunkIsRejected() {
        XCTAssertNil(origin(""))
        XCTAssertNil(origin("ftp://files.example.com"))
        XCTAssertNil(origin("https://user:pw@evil.example.com"))
        XCTAssertNil(origin("zeron://open/chat/c1"))
    }

    /// The desktop's QR (crates/engine/src/auth/pairing.rs) and the older
    /// token links, whose token is ignored.
    func testPairingCodesCarryTheOrigin() {
        XCTAssertEqual(origin("zeron://pair?v=1&origin=http%3A%2F%2F192.168.1.20%3A8787"), "http://192.168.1.20:8787")
        XCTAssertEqual(origin("http://192.168.1.20:8787/pair?v=1&token=cmt_pair_abc"), "http://192.168.1.20:8787")
        XCTAssertNil(origin("zeron://pair?v=1"))
    }

    /// v2 links (device keys) add a single-use code and the edge's pin.
    func testV2LinksCarryCodeAndPin() {
        let v2 = SelfHost.pairLink("zeron://pair?v=2&origin=http%3A%2F%2F192.168.1.20%3A8787&code=ABCD-1234&pin=0123456789abcdef")
        XCTAssertEqual(v2, .init(origin: URL(string: "http://192.168.1.20:8787")!, code: "ABCD-1234", pin: "0123456789abcdef"))
        XCTAssertEqual(origin("zeron://pair?v=2&origin=https%3A%2F%2Fzeron.example.com&code=X&pin=Y"), "https://zeron.example.com")

        let v1 = SelfHost.pairLink("zeron://pair?v=1&origin=http%3A%2F%2F192.168.1.20%3A8787")
        XCTAssertNil(v1?.code)
        XCTAssertNil(v1?.pin)
        XCTAssertNil(SelfHost.pairLink("zeron://pair?v=2&origin=http%3A%2F%2Fmac.local%3A8787&code=&pin=")?.code)
        XCTAssertNil(SelfHost.pairLink("http://192.168.1.20:8787")?.code)
        XCTAssertNil(SelfHost.pairLink("zeron://pair?v=2&code=X&pin=Y"))
    }

    func testDeviceKeyEdgesAreSelfHosted() throws {
        let required = try SelfHost.health(from: Data(#"{"ok":true,"auth":"device-keys","edgePin":"0123456789abcdef"}"#.utf8))
        XCTAssertEqual(required.auth, "device-keys")
        XCTAssertEqual(required.edgePin, "0123456789abcdef")
        XCTAssertEqual(try SelfHost.identity(fromHealth: Data(#"{"ok":true,"auth":"device-keys"}"#.utf8)), .init(userId: "local", orgId: "local"))

        let transition = try SelfHost.health(from: Data(#"{"ok":true,"auth":"none","userId":"dan","orgId":"home","edgePin":"0123456789abcdef"}"#.utf8))
        XCTAssertEqual(transition, .init(auth: "none", identity: .init(userId: "dan", orgId: "home"), edgePin: "0123456789abcdef"))
        XCTAssertNil(try SelfHost.health(from: Data(#"{"ok":true,"auth":"none"}"#.utf8)).edgePin)
    }

    func testOnlyACodedLinkToTheSameDevEdgeOffersAnUpgrade() {
        let edge = "http://192.168.1.20:8787"
        let coded = SelfHost.pairLink("zeron://pair?v=2&origin=http%3A%2F%2F192.168.1.20%3A8787&code=C&pin=P")!
        let dev = Credentials.dev(userId: "local", orgId: "local")
        let key = Credentials.deviceKey(userId: "local", orgId: "local", deviceId: "dk-1", privateKeyPkcs8B64: "k", edgePin: "P")
        XCTAssertTrue(SelfHost.offersUpgrade(coded, stored: dev, activeEdge: edge))
        XCTAssertFalse(SelfHost.offersUpgrade(coded, stored: key, activeEdge: edge))
        XCTAssertFalse(SelfHost.offersUpgrade(coded, stored: dev, activeEdge: "http://other:8787"))
        XCTAssertFalse(SelfHost.offersUpgrade(coded, stored: nil, activeEdge: nil))
        XCTAssertFalse(SelfHost.offersUpgrade(SelfHost.pairLink(edge)!, stored: dev, activeEdge: edge))
    }

    func testOnlyAnOpenEdgeIsSelfHosted() throws {
        let open = Data(#"{"ok":true,"auth":"none","userId":"dan","orgId":"home"}"#.utf8)
        XCTAssertEqual(try SelfHost.identity(fromHealth: open), .init(userId: "dan", orgId: "home"))
        let blank = Data(#"{"ok":true,"auth":"none","userId":" "}"#.utf8)
        XCTAssertEqual(try SelfHost.identity(fromHealth: blank), .init(userId: "local", orgId: "local"))

        XCTAssertThrowsError(try SelfHost.identity(fromHealth: Data(#"{"ok":true,"auth":"workos"}"#.utf8))) {
            XCTAssertEqual($0 as? SelfHost.Failure, .notSelfHosted(auth: "workos"))
        }
        XCTAssertThrowsError(try SelfHost.identity(fromHealth: Data(#"{"ok":true,"auth":"dev"}"#.utf8))) {
            XCTAssertEqual($0 as? SelfHost.Failure, .notSelfHosted(auth: "dev"))
        }
        XCTAssertThrowsError(try SelfHost.identity(fromHealth: Data("<html>".utf8))) {
            XCTAssertEqual($0 as? SelfHost.Failure, .notSelfHosted(auth: nil))
        }
    }
}
