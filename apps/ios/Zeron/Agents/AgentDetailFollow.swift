// Following one Agent's host-side state (`AgentDetail`, then
// `WatchAgentDetail`) while its screen shows. The core reads the Agent's
// host from the registry and shapes each frame (Board groups, memory
// files). When the stream ends it is opened again: from 2s
// after a dropped link, once a minute for a host without the Agent RPCs.

import Foundation

@MainActor
final class AgentDetailFollow {
    private let agentId: String
    private weak var app: AppModel?
    private let onDetail: (AgentDetailView) -> Void
    private let onProblem: (String) -> Void
    private var task: Task<Void, Never>?
    private var watch: HostWatch?
    private var ended: AsyncStream<Void>.Continuation?

    /// `onProblem` says why nothing current is shown (host offline, …).
    init(agentId: String, app: AppModel, onDetail: @escaping (AgentDetailView) -> Void, onProblem: @escaping (String) -> Void) {
        self.agentId = agentId
        self.app = app
        self.onDetail = onDetail
        self.onProblem = onProblem
    }

    deinit {
        task?.cancel()
        watch?.cancel()
        ended?.finish()
    }

    func start() {
        guard task == nil else { return }
        task = Task { @MainActor [weak self] in
            var attempt = 0
            while !Task.isCancelled {
                guard let self else { return }
                let failure = await self.followOnce(onOpen: { attempt = 0 })
                if Task.isCancelled { return }
                if let failure { self.onProblem(failure.localizedDescription) }
                attempt += 1
                try? await Task.sleep(for: Self.retryDelay(after: failure, attempt: attempt))
            }
        }
    }

    func stop() {
        task?.cancel()
        task = nil
        watch?.cancel()
        watch = nil
        ended?.finish()
        ended = nil
    }

    /// One read and stream, until the stream ends; the error that ended it.
    private func followOnce(onOpen: () -> Void) async -> Error? {
        guard let client = app?.client else { return RelayError.notConnected }
        let method = "WatchAgentDetail"
        do {
            onDetail(try await client.agentDetail(agentId: agentId))
            let (stream, continuation) = AsyncStream<Void>.makeStream()
            ended = continuation
            let sink = AgentDetailBridge(
                onDetail: { [weak self] detail in self?.onDetail(detail) },
                onEnd: { continuation.finish() }
            )
            watch = try await client.watchAgentDetail(agentId: agentId, sink: sink)
            onOpen()
            for await _ in stream {}
            watch = nil
            return nil
        } catch {
            return HostRelay.relayError(error, method: method)
        }
    }

    nonisolated static func retryDelay(after error: Error?, attempt: Int) -> Duration {
        if let relayError = error as? RelayError, case .rpc = relayError { return .seconds(60) }
        return .seconds(min(30, 2 << min(max(attempt, 0), 4)))
    }
}

/// Frames arrive on a core thread; hop to main.
private final class AgentDetailBridge: AgentDetailSink, @unchecked Sendable {
    private let detail: @MainActor (AgentDetailView) -> Void
    private let end: @Sendable () -> Void

    init(onDetail: @escaping @MainActor (AgentDetailView) -> Void, onEnd: @escaping @Sendable () -> Void) {
        detail = onDetail
        end = onEnd
    }

    func onDetail(detail frame: AgentDetailView) {
        DispatchQueue.main.async { [detail] in MainActor.assumeIsolated { detail(frame) } }
    }

    func onEnd() {
        end()
    }
}
