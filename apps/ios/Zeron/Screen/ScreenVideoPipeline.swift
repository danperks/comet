import Foundation

/// Per-interval pressure observed between the screen transport and the display layer.
///
/// `H264VideoRenderer.drainPressureMetrics()` resets every counter after reading it.
/// Queue depths and `configurationGeneration` are point-in-time snapshots.
struct ScreenVideoPressureMetrics: Equatable, Sendable {
    var ingressReceivedFrames: UInt64 = 0
    var ingressCoalescedFrames: UInt64 = 0
    var ingressKeyframeProtectedDrops: UInt64 = 0

    var decodeSubmittedFrames: UInt64 = 0
    var decodeDroppedAwaitingConfiguration: UInt64 = 0
    var decodeDroppedAwaitingKeyframe: UInt64 = 0
    var decodeDroppedStaleConfiguration: UInt64 = 0
    var decodeFailedFrames: UInt64 = 0
    var decodeLatencyMicrosTotal: UInt64 = 0
    var decodeLatencyMicrosMax: UInt64 = 0
    var decodeLatencySamples: UInt64 = 0

    var displayProducedFrames: UInt64 = 0
    var displayEnqueuedFrames: UInt64 = 0
    var displayCoalescedFrames: UInt64 = 0
    var displayBackpressuredFrames: UInt64 = 0
    var displayDroppedStaleFrames: UInt64 = 0
    var displayFailedFrames: UInt64 = 0
    var displayLayerFlushes: UInt64 = 0
    var displayLatencyMicrosMax: UInt64 = 0

    var recoveryEvents: UInt64 = 0
    var recoveryDecoderRebuilds: UInt64 = 0
    var recoveryIDRRequests: UInt64 = 0
    var recoveryIDRRequestsSuppressed: UInt64 = 0

    var configurationsApplied: UInt64 = 0
    var configurationFailures: UInt64 = 0

    var configurationGeneration: UInt64 = 0
    var ingressQueueDepth: UInt8 = 0
    var decodeInFlightDepth: UInt8 = 0
    var displayQueueDepth: UInt8 = 0

    var ingressDroppedFrames: UInt64 {
        ingressCoalescedFrames + ingressKeyframeProtectedDrops
    }

    var decodeDroppedFrames: UInt64 {
        decodeDroppedAwaitingConfiguration
            + decodeDroppedAwaitingKeyframe
            + decodeDroppedStaleConfiguration
            + decodeFailedFrames
    }

    var displayDroppedFrames: UInt64 {
        displayCoalescedFrames + displayDroppedStaleFrames + displayFailedFrames
    }

    var decodeLatencyMicrosAverage: UInt64 {
        decodeLatencySamples == 0 ? 0 : decodeLatencyMicrosTotal / decodeLatencySamples
    }
}

/// Lock-protected because pressure is recorded by transport, decode, VideoToolbox,
/// and main-display queues.
final class ScreenVideoPressureAccumulator: @unchecked Sendable {
    private let lock = NSLock()
    private var interval = ScreenVideoPressureMetrics()

    func record(_ update: (inout ScreenVideoPressureMetrics) -> Void) {
        lock.withLock {
            update(&interval)
        }
    }

    func drain(
        configurationGeneration: UInt64,
        ingressQueueDepth: UInt8,
        decodeInFlightDepth: UInt8,
        displayQueueDepth: UInt8
    ) -> ScreenVideoPressureMetrics {
        lock.withLock {
            var drained = interval
            interval = ScreenVideoPressureMetrics()
            drained.configurationGeneration = configurationGeneration
            drained.ingressQueueDepth = ingressQueueDepth
            drained.decodeInFlightDepth = decodeInFlightDepth
            drained.displayQueueDepth = displayQueueDepth
            return drained
        }
    }
}

/// Pure latest-frame state used by the renderer's serial worker and unit tests.
///
/// Control transitions are never coalesced. A transition clears any pending frame,
/// and the next frame is tagged with the transition's generation. Frames have one
/// pending slot; a queued keyframe is retained over a newer delta frame.
struct ScreenVideoIngressState {
    struct ConfigurationWork {
        var generation: UInt64
        var configuration: VideoConfiguration
    }

    struct InvalidationWork {
        var generation: UInt64
    }

    struct FrameWork {
        var generation: UInt64
        var frame: VideoFrame
        var dependencyBroken: Bool
        var ingressNanoseconds: UInt64
    }

    enum Work {
        case configuration(ConfigurationWork)
        case invalidation(InvalidationWork)
        case frame(FrameWork)
    }

    struct TransitionResult: Equatable {
        var generation: UInt64
        var droppedPendingFrame: Bool
    }

    enum FrameResult: Equatable {
        case queued
        case replacedPending
        case droppedToPreserveKeyframe
    }

    private enum Control {
        case configuration(ConfigurationWork)
        case invalidation(InvalidationWork)
    }

    private(set) var generation: UInt64 = 0
    private var controls: [Control] = []
    private var pendingFrame: (
        generation: UInt64,
        frame: VideoFrame,
        ingressNanoseconds: UInt64
    )?
    private var lastFrameId: UInt64?
    private var dependencyBroken = false

    var pendingFrameDepth: UInt8 { pendingFrame == nil ? 0 : 1 }
    var hasControl: Bool { !controls.isEmpty }
    var hasFrame: Bool { pendingFrame != nil }

    mutating func enqueueConfiguration(
        _ configuration: VideoConfiguration
    ) -> TransitionResult {
        generation &+= 1
        let dropped = pendingFrame != nil
        pendingFrame = nil
        lastFrameId = nil
        dependencyBroken = false
        controls.append(.configuration(ConfigurationWork(
            generation: generation,
            configuration: configuration
        )))
        return TransitionResult(generation: generation, droppedPendingFrame: dropped)
    }

    mutating func enqueueInvalidation() -> TransitionResult {
        generation &+= 1
        let dropped = pendingFrame != nil
        pendingFrame = nil
        lastFrameId = nil
        dependencyBroken = false
        controls.append(.invalidation(InvalidationWork(generation: generation)))
        return TransitionResult(generation: generation, droppedPendingFrame: dropped)
    }

    mutating func enqueueFrame(
        _ frame: VideoFrame,
        nowNanoseconds: UInt64 = DispatchTime.now().uptimeNanoseconds
    ) -> FrameResult {
        if let lastFrameId,
           frame.frameId > lastFrameId,
           frame.frameId - lastFrameId > 1,
           !frame.keyframe {
            dependencyBroken = true
        }
        lastFrameId = frame.frameId
        guard let pending = pendingFrame else {
            if frame.keyframe {
                dependencyBroken = false
            }
            pendingFrame = (generation, frame, nowNanoseconds)
            return .queued
        }

        if pending.frame.keyframe, !frame.keyframe {
            // Dropping a delta after the retained keyframe breaks the dependency
            // chain for any subsequent deltas.
            dependencyBroken = true
            return .droppedToPreserveKeyframe
        }

        if frame.keyframe {
            dependencyBroken = false
        } else {
            dependencyBroken = true
        }
        pendingFrame = (generation, frame, nowNanoseconds)
        return .replacedPending
    }

    mutating func popControl() -> Work? {
        guard !controls.isEmpty else { return nil }
        switch controls.removeFirst() {
        case let .configuration(work):
            return .configuration(work)
        case let .invalidation(work):
            return .invalidation(work)
        }
    }

    mutating func popFrame() -> Work? {
        guard let pendingFrame else { return nil }
        self.pendingFrame = nil
        return .frame(FrameWork(
            generation: pendingFrame.generation,
            frame: pendingFrame.frame,
            dependencyBroken: dependencyBroken,
            ingressNanoseconds: pendingFrame.ingressNanoseconds
        ))
    }
}

/// Monotonic cooldown for decoder-triggered IDR requests.
struct ScreenVideoRecoveryGate {
    var cooldownNanoseconds: UInt64
    private(set) var lastRequestNanoseconds: UInt64?

    init(cooldownNanoseconds: UInt64) {
        self.cooldownNanoseconds = cooldownNanoseconds
    }

    mutating func shouldRequestIDR(nowNanoseconds: UInt64) -> Bool {
        if let lastRequestNanoseconds,
           nowNanoseconds >= lastRequestNanoseconds,
           nowNanoseconds - lastRequestNanoseconds < cooldownNanoseconds {
            return false
        }
        lastRequestNanoseconds = nowNanoseconds
        return true
    }

    mutating func reset() {
        lastRequestNanoseconds = nil
    }
}
