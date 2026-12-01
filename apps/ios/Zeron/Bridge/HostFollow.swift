// Following one host stream for as long as a screen wants it (a chat's
// sleeps, its secure-input requests): open it on the chat's host, hand every
// item over, and when it ends — link dropped, host restarted — open it again.
// A dropped link is retried from 2s; a host that doesn't know the method (an
// engine without the feature) is asked again once a minute.

import Foundation
import UIKit

@MainActor
final class HostFollow<Item: Decodable & Sendable> {
    private let openStream: () async throws -> AsyncThrowingStream<Item, Error>?
    private let onItem: (Item) -> Void
    private let onGone: () -> Void
    private var task: Task<Void, Never>?
    private var attempt = 0
    private var backoffSleep: Task<Void, Never>?
    private var retryImmediately = false

    /// `relay` is asked afresh on every (re)open, so a chat whose host
    /// changed follows it. `onGone` runs whenever the stream ends, before the
    /// retry wait: what it showed is no longer known to be current.
    /// Capture owners weakly in the closures; the follow holds them.
    convenience init(method: String, params: [String: Any] = [:], relay: @escaping () -> HostRelay?,
                     onItem: @escaping (Item) -> Void, onGone: @escaping () -> Void) {
        self.init(
            openStream: {
                guard let relay = relay() else { return nil }
                return try await relay.stream(method: method, params: params)
            },
            onItem: onItem,
            onGone: onGone
        )
    }

    init(openStream: @escaping () async throws -> AsyncThrowingStream<Item, Error>?,
         onItem: @escaping (Item) -> Void, onGone: @escaping () -> Void) {
        self.openStream = openStream
        self.onItem = onItem
        self.onGone = onGone
    }

    deinit {
        backoffSleep?.cancel()
        task?.cancel()
    }

    var isRunning: Bool { task != nil }

    func start() {
        guard task == nil else { return }
        attempt = 0
        retryImmediately = false
        task = Task { @MainActor [weak self] in
            await self?.run()
        }
    }

    /// Wake immediately out of any retry backoff (e.g. returning to the
    /// foreground or pull-to-refresh) and reset the retry curve. If called
    /// while a stale stream is closing, skip the first retry wait as well.
    func retryNow() {
        guard task != nil else { return }
        attempt = 0
        if let sleep = backoffSleep {
            sleep.cancel()
        } else {
            retryImmediately = true
        }
    }

    func stop() {
        backoffSleep?.cancel()
        backoffSleep = nil
        task?.cancel()
        task = nil
        attempt = 0
        retryImmediately = false
    }

    private func run() async {
        while !Task.isCancelled {
            retryImmediately = false
            var failure: Error?
            do {
                if let items = try await openStream() {
                    for try await item in items {
                        attempt = 0
                        retryImmediately = false
                        onItem(item)
                    }
                }
            } catch {
                failure = error
            }
            if Task.isCancelled { return }
            onGone()
            if retryImmediately {
                retryImmediately = false
                attempt = 0
                continue
            }
            attempt += 1
            let delay = Self.retryDelay(after: failure, attempt: attempt)
            let sleep = Task<Void, Never> { _ = try? await Task.sleep(for: delay) }
            backoffSleep = sleep
            await withTaskCancellationHandler {
                await sleep.value
            } onCancel: {
                sleep.cancel()
            }
            if Task.isCancelled { return }
            if backoffSleep == sleep { backoffSleep = nil }
        }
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
