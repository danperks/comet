// Following one host stream for as long as a screen wants it (a chat's
// sleeps, its secure-input requests): open it on the chat's host, hand every
// item over, and when it ends — link dropped, host restarted — open it again.
// A dropped link is retried from 2s; a host that doesn't know the method (an
// engine without the feature) is asked again once a minute.

import Foundation
import UIKit

@MainActor
final class HostFollow<Item: Decodable & Sendable> {
    private let method: String
    private let params: [String: Any]
    private let relay: () -> HostRelay?
    private let onItem: (Item) -> Void
    private let onGone: () -> Void
    private var task: Task<Void, Never>?

    /// `relay` is asked afresh on every (re)open, so a chat whose host
    /// changed follows it. `onGone` runs whenever the stream ends, before the
    /// retry wait: what it showed is no longer known to be current.
    /// Capture owners weakly in the closures; the follow holds them.
    init(method: String, params: [String: Any] = [:], relay: @escaping () -> HostRelay?,
         onItem: @escaping (Item) -> Void, onGone: @escaping () -> Void) {
        self.method = method
        self.params = params
        self.relay = relay
        self.onItem = onItem
        self.onGone = onGone
    }

    deinit { task?.cancel() }

    var isRunning: Bool { task != nil }

    func start() {
        guard task == nil else { return }
        let method = method, params = params, relay = relay, onItem = onItem, onGone = onGone
        task = Task { @MainActor in
            var attempt = 0
            while !Task.isCancelled {
                var failure: Error?
                if let relay = relay() {
                    do {
                        let items: AsyncThrowingStream<Item, Error> = try await relay.stream(method: method, params: params)
                        for try await item in items {
                            attempt = 0
                            onItem(item)
                        }
                    } catch {
                        failure = error
                    }
                }
                if Task.isCancelled { return }
                onGone()
                attempt += 1
                try? await Task.sleep(for: Self.retryDelay(after: failure, attempt: attempt))
            }
        }
    }

    func stop() {
        task?.cancel()
        task = nil
    }

    nonisolated static func retryDelay(after error: Error?, attempt: Int) -> Duration {
        if let relayError = error as? RelayError, case .rpc = relayError { return .seconds(60) }
        return .seconds(min(30, 2 << min(max(attempt, 0), 4)))
    }
}

extension AppModel {
    /// The engine a chat runs on (nil until its row has synced).
    func hostDeviceId(ofChat chatId: String) -> String? {
        row(chatId)?.deviceId
    }

    /// Host RPC to the engine `chatId` runs on; nil while signed out, in the
    /// demo (it has no host), or before the chat's row has synced.
    func hostRelay(forChat chatId: String) -> HostRelay? {
        guard !isDemo, let device = hostDeviceId(ofChat: chatId), !device.isEmpty else { return nil }
        return hostRelay(for: device)
    }
}

extension ZeronSessionHooks {
    private static var keptKey: UInt8 = 0

    /// Keep `object` alive exactly as long as `owner` (a session screen), so
    /// a feature's controller needs no teardown call from upstream code.
    static func keep(_ object: AnyObject, aliveWith owner: UIViewController) {
        let kept: NSMutableArray
        if let existing = objc_getAssociatedObject(owner, &keptKey) as? NSMutableArray {
            kept = existing
        } else {
            kept = NSMutableArray()
            objc_setAssociatedObject(owner, &keptKey, kept, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        }
        kept.add(object)
    }
}
