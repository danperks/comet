// Any host ControlRpc method by name, unary or streamed, through the Rust
// core's relay links (`CoreClient.hostCallJson` / `hostWatchJson`,
// crates/mobile/src/client_ffi/host_bridge.rs). Feature screens that the
// core has no typed method for talk to the host through this; the call and
// stream signatures and `RelayError` match the pre-rewrite
// `DeviceRelayClient`, so code written against it carries over.

import Foundation

enum RelayError: LocalizedError, Equatable {
    case notConnected
    case hostOffline
    case rpc(String)
    case timeout

    var errorDescription: String? {
        switch self {
        case .notConnected: return "Not connected to the device"
        case .hostOffline: return "The device is offline"
        case .rpc(let message): return message
        case .timeout: return "The device didn't respond"
        }
    }
}

struct HostRelay {
    let client: CoreClient
    let deviceId: String

    /// One unary call; the reply decodes as `Response`.
    func call<Response: Decodable>(method: String, params: [String: Any] = [:]) async throws -> Response {
        let json = try Self.encode(params)
        let reply: String
        do {
            reply = try await client.hostCallJson(deviceId: deviceId, method: method, paramsJson: json)
        } catch {
            throw Self.relayError(error, method: method)
        }
        return try JSONDecoder().decode(Response.self, from: Data(reply.utf8))
    }

    /// A stream the host has acknowledged (an engine without `method` throws
    /// `.rpc("unknown method: …")` here). It finishes when the host ends it
    /// or the link drops; ending the iteration cancels it on the host.
    func stream<Response: Decodable>(method: String, params: [String: Any] = [:]) async throws -> AsyncThrowingStream<Response, Error> {
        let json = try Self.encode(params)
        let (stream, continuation) = AsyncThrowingStream<Response, Error>.makeStream()
        let watch: HostWatch
        do {
            watch = try await client.hostWatchJson(deviceId: deviceId, method: method, paramsJson: json,
                                                   sink: HostStreamBridge(continuation))
        } catch {
            continuation.finish()
            throw Self.relayError(error, method: method)
        }
        continuation.onTermination = { _ in watch.cancel() }
        return stream
    }

    static func encode(_ params: [String: Any]) throws -> String {
        let data = try JSONSerialization.data(withJSONObject: params)
        return String(decoding: data, as: UTF8.self)
    }

    /// Core errors in `DeviceRelayClient`'s terms.
    static func relayError(_ error: Error, method: String) -> Error {
        guard let core = error as? CoreError else { return error }
        switch core {
        case .Unsupported:
            return RelayError.rpc("unknown method: \(method)")
        case let .HostError(message):
            let prefix = "\(method): "
            return RelayError.rpc(message.hasPrefix(prefix) ? String(message.dropFirst(prefix.count)) : message)
        case let .HostUnavailable(message):
            return message.hasSuffix("timed out") ? RelayError.timeout : RelayError.hostOffline
        case .Closed, .Auth:
            return RelayError.notConnected
        default:
            return RelayError.rpc(core.localizedDescription)
        }
    }
}

/// Stream items arrive on a core thread; the continuation is thread-safe.
private final class HostStreamBridge<Response: Decodable>: HostStreamSink, @unchecked Sendable {
    private let continuation: AsyncThrowingStream<Response, Error>.Continuation

    init(_ continuation: AsyncThrowingStream<Response, Error>.Continuation) {
        self.continuation = continuation
    }

    func onItem(json: String) {
        do {
            continuation.yield(try JSONDecoder().decode(Response.self, from: Data(json.utf8)))
        } catch {
            continuation.finish(throwing: error)
        }
    }

    func onEnd() {
        continuation.finish()
    }
}

extension AppModel {
    /// Host RPC to `deviceId` (nil while signed out).
    func hostRelay(for deviceId: String) -> HostRelay? {
        client.map { HostRelay(client: $0, deviceId: deviceId) }
    }
}
