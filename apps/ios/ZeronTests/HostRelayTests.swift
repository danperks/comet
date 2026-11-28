// The host-RPC bridge from Swift: params encoding, core errors in
// `DeviceRelayClient`'s terms, and a real round trip through the FFI against
// the offline demo core (which has no host, so every method is unknown).

import XCTest
@testable import Zeron

final class HostRelayTests: XCTestCase {
    func testParamsEncodeAsAJSONObject() throws {
        XCTAssertEqual(try HostRelay.encode([:]), "{}")
        let json = try HostRelay.encode(["chatId": "c1"])
        let object = try JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: String]
        XCTAssertEqual(object, ["chatId": "c1"])
    }

    func testCoreErrorsMapToRelayErrors() {
        func map(_ error: CoreError) -> RelayError? {
            HostRelay.relayError(error, method: "WakeNow") as? RelayError
        }
        XCTAssertEqual(map(.Unsupported(message: "WakeNow on dev-mac")), .rpc("unknown method: WakeNow"))
        XCTAssertEqual(map(.HostError(message: "WakeNow: no such chat")), .rpc("no such chat"))
        XCTAssertEqual(map(.HostUnavailable(message: "WakeNow on dev-mac timed out")), .timeout)
        XCTAssertEqual(map(.HostUnavailable(message: "dev-mac: connection closed")), .hostOffline)
        XCTAssertEqual(map(.Closed), .notConnected)
    }

    func testTheDemoCoreAnswersUnknownMethodThroughTheBridge() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("host-relay-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let config = CoreConfig(edgeUrl: "https://edge.invalid", dataDir: dir.path, deviceId: "ios-test",
                                deviceName: "Test", platform: "ios", appVersion: "0")
        let client = try CoreClient(config: config, credentials: .demo(options: AppModel.demoOptions()),
                                    listener: SilentListener())
        defer { client.shutdown() }
        let relay = HostRelay(client: client, deviceId: "dev-mac")

        struct Reply: Decodable {}
        do {
            let _: Reply = try await relay.call(method: "ListDisplays")
            XCTFail("demo has no host")
        } catch {
            XCTAssertEqual(error as? RelayError, .rpc("unknown method: ListDisplays"))
        }
        do {
            let _: AsyncThrowingStream<Reply, Error> = try await relay.stream(method: "WatchSleeps")
            XCTFail("demo has no host")
        } catch {
            XCTAssertEqual(error as? RelayError, .rpc("unknown method: WatchSleeps"))
        }
    }
}

private final class SilentListener: ClientListener, @unchecked Sendable {
    func onEvent(event: ClientEvent) {}
}
