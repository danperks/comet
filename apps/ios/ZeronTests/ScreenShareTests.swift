import XCTest
@testable import Zeron

final class ScreenShareTests: XCTestCase {
    func testSdpRoundTripCandidates() {
        let sdp = """
        v=0
        o=- sess-1 0 IN IP4 0.0.0.0
        s=comet-screen
        t=0 0
        a=ice-ufrag:sess-1
        a=ice-pwd:tok-secret
        m=application 49152 TCP/COMET 0
        c=IN IP4 0.0.0.0
        a=setup:passive
        a=mid:0
        a=candidate:1 1 TCP 2130706431 192.168.1.20 49152 typ host tcptype passive
        a=candidate:2 1 TCP 2130705431 203.0.113.4 49152 typ srflx tcptype passive
        """
        let parsed = ScreenSDP.parse(sdp)
        XCTAssertEqual(parsed?.sessionId, "sess-1")
        XCTAssertEqual(parsed?.token, "tok-secret")
        XCTAssertEqual(parsed?.port, 49152)
        XCTAssertEqual(parsed?.candidates.count, 2)
        XCTAssertEqual(parsed?.candidates[0].ip, "192.168.1.20")
        XCTAssertFalse(parsed?.candidates[0].isSrflx ?? true)
        XCTAssertTrue(parsed?.candidates[1].isSrflx ?? false)
        XCTAssertNil(parsed?.quic)
    }

    func testSdpParsesQuicOffer() {
        let hex = String(repeating: "ab", count: 32)
        let sdp = """
        v=0
        a=ice-ufrag:sess-2
        a=ice-pwd:tok
        m=application 49152 TCP/COMET 0
        a=comet-quic:49153
        a=comet-cert-sha256:\(hex)
        a=candidate:1 1 TCP 2130706431 192.168.1.20 49152 typ host tcptype passive
        """
        let parsed = ScreenSDP.parse(sdp)
        XCTAssertEqual(parsed?.quic?.port, 49153)
        XCTAssertEqual(parsed?.quic?.certSHA256, Data(repeating: 0xAB, count: 32))
    }

    func testSdpParsesRelayAndQuicMapping() {
        let hex = String(repeating: "ab", count: 32)
        let sdp = """
        a=ice-ufrag:sess-4
        a=ice-pwd:tok
        m=application 49152 TCP/COMET 0
        a=comet-quic:49153
        a=comet-cert-sha256:\(hex)
        a=comet-quic-srflx:203.0.113.7:61001
        a=comet-relay:wss://edge.example/screen/sess-4/ws
        a=candidate:1 1 TCP 2130706431 192.168.1.20 49152 typ host tcptype passive
        a=candidate:2 1 TCP 1694498815 203.0.113.7 49152 typ srflx raddr 0.0.0.0 rport 0
        """
        let parsed = ScreenSDP.parse(sdp)
        XCTAssertEqual(parsed?.relayURL?.absoluteString, "wss://edge.example/screen/sess-4/ws")
        XCTAssertEqual(parsed?.quic?.port, 49153)
        XCTAssertEqual(parsed?.quic?.srflxIP, "203.0.113.7")
        XCTAssertEqual(parsed?.quic?.srflxPort, 61001)
        let targets = ScreenP2PClient.quicTargets(parsed!.candidates, parsed!.quic!)
        XCTAssertEqual(targets.map { "\($0.ip):\($0.port)" }, [
            "192.168.1.20:49153", "203.0.113.7:61001",
        ])
    }

    func testSdpIgnoresRelayThatIsNotAWebSocket() {
        let sdp = """
        a=ice-ufrag:sess-5
        a=ice-pwd:tok
        a=comet-relay:https://edge.example/screen/sess-5/ws
        a=candidate:1 1 TCP 2130706431 192.168.1.20 49152 typ host tcptype passive
        """
        XCTAssertNil(ScreenSDP.parse(sdp)?.relayURL)
    }

    func testSdpIgnoresMalformedQuicOffer() {
        let sdp = """
        a=ice-ufrag:sess-3
        a=ice-pwd:tok
        m=application 49152 TCP/COMET 0
        a=comet-quic:49153
        a=comet-cert-sha256:not-hex
        a=candidate:1 1 TCP 2130706431 192.168.1.20 49152 typ host tcptype passive
        """
        let parsed = ScreenSDP.parse(sdp)
        XCTAssertNotNil(parsed)
        XCTAssertNil(parsed?.quic)
    }

    func testOfferAnswerIceSerde() throws {
        let offerJson = """
        {"sessionId":"s1","role":"preview","offer":{"type":"offer","sdp":"v=0"}}
        """.data(using: .utf8)!
        let offer = try JSONDecoder().decode(ScreenStart.self, from: """
        {"sessionId":"s1","role":"preview","offer":{"type":"offer","sdp":"v=0"}}
        """.data(using: .utf8)!)
        XCTAssertEqual(offer.sessionId, "s1")
        XCTAssertEqual(offer.role, .preview)
        XCTAssertEqual(offer.offer.type, "offer")

        let ice = IceCandidate(candidate: "candidate:1 1 TCP 1 127.0.0.1 1 typ host", sdpMid: "0", sdpMLineIndex: 0)
        let data = try JSONEncoder().encode(ice)
        let obj = try JSONSerialization.jsonObject(with: data) as? [String: Any]
        XCTAssertEqual(obj?["sdpMid"] as? String, "0")
        _ = offerJson
    }

    func testHideScreenUIWhenNoDisplays() throws {
        let hidden = try JSONDecoder().decode(ScreenCapability.self, from: """
        {"supported":false,"permission":"unsupported","canShare":false,"displayCount":0}
        """.data(using: .utf8)!)
        XCTAssertTrue(hidden.hideScreenUI)

        let headless = try JSONDecoder().decode(ScreenCapability.self, from: """
        {"supported":true,"permission":"granted","canShare":false,"displayCount":0}
        """.data(using: .utf8)!)
        XCTAssertTrue(headless.hideScreenUI)

        let denied = try JSONDecoder().decode(ScreenCapability.self, from: """
        {"supported":true,"permission":"denied","canShare":false}
        """.data(using: .utf8)!)
        XCTAssertFalse(denied.hideScreenUI)

        let live = try JSONDecoder().decode(ScreenCapability.self, from: """
        {"supported":true,"permission":"granted","canShare":true,"displayCount":2}
        """.data(using: .utf8)!)
        XCTAssertFalse(live.hideScreenUI)

        let legacy = try JSONDecoder().decode(ScreenCapability.self, from: """
        {"supported":true,"permission":"granted","canShare":true}
        """.data(using: .utf8)!)
        XCTAssertEqual(legacy.displayCount, nil)
        XCTAssertFalse(legacy.hideScreenUI)
    }

    /// Same vectors as the engine's `tcp_fallback_stays_on_private_networks`.
    func testTcpFallbackStaysOnPrivateNetworks() {
        for ok in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "172.31.255.255", "192.168.1.20",
            "100.64.0.1", "100.127.255.255", "::1", "fc00::1", "fd12:3456::1", "fe80::1",
            "::ffff:192.168.1.2",
        ] {
            XCTAssertTrue(ScreenTCPFallback.allowed(ok), ok)
        }
        for denied in [
            "8.8.8.8", "172.32.0.1", "100.128.0.1", "100.63.255.255", "203.0.113.4",
            "169.254.1.1", "2001:db8::1", "fec0::1", "::ffff:8.8.8.8", "not-an-ip",
        ] {
            XCTAssertFalse(ScreenTCPFallback.allowed(denied), denied)
        }
    }

    func testTcpFallbackNeverDialsPublicCandidates() async {
        let sdp = """
        a=ice-ufrag:sess-4\r
        a=ice-pwd:tok\r
        m=application 49152 TCP/COMET 0\r
        a=candidate:1 1 TCP 2130706431 203.0.113.4 49152 typ srflx tcptype passive\r
        """
        do {
            try await ScreenP2PClient().connect(sdp: sdp)
            XCTFail("dialed a public candidate over plaintext TCP")
        } catch {
            XCTAssertEqual(error.localizedDescription, ScreenP2PError.noPrivateRoute.localizedDescription)
        }
    }

    func testSharingOffRefusalIsShownAsIs() {
        // zeron_proto::screen::SHARING_OFF_ERROR, as the relay's `err` carries it.
        let refusal = "screen sharing is off on this device: turn on "
            + "\"Allow screen sharing from my other devices\" in its Settings"
        let failure = ScreenShareFailure(message: RelayError.rpc(refusal).localizedDescription)
        XCTAssertEqual(failure, .sharingOff(refusal))
        XCTAssertEqual(failure.title, "Screen sharing is off")
        XCTAssertEqual(failure.detail, refusal)

        XCTAssertEqual(ScreenShareFailure(message: "unknown method: StartScreenShare"), .unsupported)
        let other = ScreenShareFailure(message: "direct connect failed")
        XCTAssertNil(other.title)
        XCTAssertEqual(other.detail, "direct connect failed")
    }
}
