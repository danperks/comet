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
