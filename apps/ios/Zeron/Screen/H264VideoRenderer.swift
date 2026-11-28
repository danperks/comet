// VideoToolbox decode of Annex-B H.264/HEVC to an AVSampleBufferDisplayLayer.
// (Started as a port of TinySrv SharedRemote/H264VideoRenderer.swift.)

@preconcurrency import AVFoundation
@preconcurrency import CoreGraphics
@preconcurrency import CoreMedia
@preconcurrency import VideoToolbox
import Foundation
import os

enum VideoRendererError: LocalizedError {
    case invalidParameterSets
    case malformedFrame
    case decoder(String)
    case decoderStatus(OSStatus)

    var errorDescription: String? {
        switch self {
        case .invalidParameterSets: "The video stream did not include valid parameter sets."
        case .malformedFrame: "The video frame was malformed."
        case let .decoder(message): "Video decoder failed: \(message)"
        case let .decoderStatus(status): "Video decoder failed with status \(status)."
        }
    }
}

enum ScreenVideoRendererEvent: Equatable, Sendable {
    /// The decoder has lost its reference chain. The transport should send
    /// `ScreenWire.ControlMessage.keyframeRequest` on its ordered control stream.
    case requestIDR(configurationGeneration: UInt64)
    case failed(String)
}

/// A serial, latest-frame decode pipeline.
///
/// Its public ingress methods only update a lock-protected capacity-one slot.
/// Annex-B conversion, CM sample construction, decoder creation/invalidation,
/// and VideoToolbox submission all run on `decodeQueue`, never MainActor.
final class H264VideoRenderer: @unchecked Sendable {
    static let maxConsecutiveDecodeFailures = 3
    static let defaultIDRRequestCooldownNanoseconds: UInt64 = 1_000_000_000

    private static let logger = Logger(
        subsystem: "sh.zeron.ios",
        category: "video-renderer"
    )

    let events: AsyncStream<ScreenVideoRendererEvent>

    private let eventContinuation: AsyncStream<ScreenVideoRendererEvent>.Continuation
    private let decodeQueue = DispatchQueue(
        label: "sh.zeron.ios.screen-video-decode",
        qos: .userInteractive
    )
    private let pressure = ScreenVideoPressureAccumulator()

    // Ingress scheduling state. There is one pending compressed frame plus at
    // most one frame submitted asynchronously to VideoToolbox.
    private let ingressLock = NSLock()
    private var ingress = ScreenVideoIngressState()
    private var workerScheduled = false
    private var inFlightToken: UInt64?
    private var nextInFlightToken: UInt64 = 0

    // Decode state is confined to decodeQueue.
    private var formatDescription: CMVideoFormatDescription?
    private var decoder: DecoderResources?
    private var activeGeneration: UInt64 = 0
    private var awaitingKeyframe = true
    private var consecutiveDecodeFailures = 0
    private var recoveryGate: ScreenVideoRecoveryGate

    // VideoToolbox reports asynchronous failures on its callback queue.
    private let asynchronousStatusLock = NSLock()
    private var asynchronousStatus: (generation: UInt64, status: OSStatus)?
    private var asynchronousSuccessGeneration: UInt64?

    // A separate capacity-one decoded-frame slot bridges the VT callback queue
    // to AVSampleBufferDisplayLayer on main.
    private let displayLock = NSLock()
    private weak var displayLayer: AVSampleBufferDisplayLayer?
    private var displayGeneration: UInt64 = 0
    private var pendingDisplaySample: SendableSampleBuffer?
    private var displayDrainScheduled = false

    init(
        idrRequestCooldownNanoseconds: UInt64 = H264VideoRenderer
            .defaultIDRRequestCooldownNanoseconds
    ) {
        let pair = AsyncStream<ScreenVideoRendererEvent>.makeStream(
            bufferingPolicy: .bufferingNewest(8)
        )
        events = pair.stream
        eventContinuation = pair.continuation
        recoveryGate = ScreenVideoRecoveryGate(
            cooldownNanoseconds: idrRequestCooldownNanoseconds
        )
    }

    deinit {
        eventContinuation.finish()
        if let decoder {
            // A callback can temporarily be the renderer's last owner. Never
            // wait for that callback from inside its own deinit stack.
            decodeQueue.async {
                VTDecompressionSessionWaitForAsynchronousFrames(decoder.session)
                VTDecompressionSessionInvalidate(decoder.session)
                _ = decoder.callbackContext
            }
        }
    }

    /// Called by the UIViewRepresentable lifecycle on main.
    func attach(_ layer: AVSampleBufferDisplayLayer) {
        dispatchPrecondition(condition: .onQueue(.main))
        let generation = displayLock.withLock { () -> UInt64? in
            displayLayer = layer
            guard pendingDisplaySample != nil, !displayDrainScheduled else {
                return nil
            }
            displayDrainScheduled = true
            return displayGeneration
        }
        if let generation {
            DispatchQueue.main.async { [weak self] in
                self?.drainDisplayOnMain(generation: generation)
            }
        }
    }

    /// Orders a hard decoder transition without doing decoder work on the caller.
    @discardableResult
    func configure(_ configuration: VideoConfiguration) -> UInt64 {
        var shouldSchedule = false
        let transition = ingressLock.withLock { () -> ScreenVideoIngressState.TransitionResult in
            let transition = ingress.enqueueConfiguration(configuration)
            if !workerScheduled {
                workerScheduled = true
                shouldSchedule = true
            }
            return transition
        }
        if transition.droppedPendingFrame {
            pressure.record { $0.ingressCoalescedFrames += 1 }
        }
        if shouldSchedule {
            scheduleWorker()
        }
        return transition.generation
    }

    /// Adds a compressed frame to the latest-wins capacity-one slot.
    ///
    /// A queued keyframe is never displaced by a delta frame. Dropping any
    /// inter-frame dependency causes the worker to gate deltas and emit a
    /// cooldown-limited IDR request.
    func submit(_ frame: VideoFrame) {
        pressure.record { $0.ingressReceivedFrames += 1 }
        var shouldSchedule = false
        let result = ingressLock.withLock { () -> ScreenVideoIngressState.FrameResult in
            let result = ingress.enqueueFrame(frame)
            if !workerScheduled, inFlightToken == nil {
                workerScheduled = true
                shouldSchedule = true
            }
            return result
        }
        switch result {
        case .queued:
            break
        case .replacedPending:
            pressure.record { $0.ingressCoalescedFrames += 1 }
        case .droppedToPreserveKeyframe:
            pressure.record { $0.ingressKeyframeProtectedDrops += 1 }
        }
        if shouldSchedule {
            scheduleWorker()
        }
    }

    /// Orders teardown on the decode queue. It never waits on MainActor.
    func invalidate() {
        var shouldSchedule = false
        let transition = ingressLock.withLock { () -> ScreenVideoIngressState.TransitionResult in
            let transition = ingress.enqueueInvalidation()
            if !workerScheduled {
                workerScheduled = true
                shouldSchedule = true
            }
            return transition
        }
        if transition.droppedPendingFrame {
            pressure.record { $0.ingressCoalescedFrames += 1 }
        }
        if shouldSchedule {
            scheduleWorker()
        }
    }

    /// Returns interval deltas and resets them. Queue depths and generation are
    /// sampled at the instant of the call, ready for transport feedback wiring.
    func drainPressureMetrics() -> ScreenVideoPressureMetrics {
        let ingressSnapshot = ingressLock.withLock {
            (
                generation: ingress.generation,
                pending: ingress.pendingFrameDepth,
                inFlight: inFlightToken == nil ? UInt8(0) : UInt8(1)
            )
        }
        let displayDepth = displayLock.withLock {
            pendingDisplaySample == nil ? UInt8(0) : UInt8(1)
        }
        return pressure.drain(
            configurationGeneration: ingressSnapshot.generation,
            ingressQueueDepth: ingressSnapshot.pending,
            decodeInFlightDepth: ingressSnapshot.inFlight,
            displayQueueDepth: displayDepth
        )
    }

    private func scheduleWorker() {
        decodeQueue.async { [self] in
            drainIngress()
        }
    }

    private func drainIngress() {
        dispatchPrecondition(condition: .onQueue(decodeQueue))
        dispatchPrecondition(condition: .notOnQueue(.main))

        while true {
            let work = ingressLock.withLock { () -> ScreenVideoIngressState.Work? in
                if let control = ingress.popControl() {
                    return control
                }
                if inFlightToken == nil, let frame = ingress.popFrame() {
                    return frame
                }
                workerScheduled = false
                return nil
            }
            guard let work else { return }

            switch work {
            case let .configuration(configuration):
                applyConfiguration(configuration)
            case let .invalidation(invalidation):
                applyInvalidation(invalidation)
            case let .frame(frame):
                processFrame(frame)
            }
        }
    }

    private func applyConfiguration(_ work: ScreenVideoIngressState.ConfigurationWork) {
        dispatchPrecondition(condition: .onQueue(decodeQueue))
        activeGeneration = work.generation
        awaitingKeyframe = true
        consecutiveDecodeFailures = 0
        recoveryGate.reset()
        asynchronousStatusLock.withLock {
            asynchronousStatus = nil
            asynchronousSuccessGeneration = nil
        }
        cancelInFlightForTransition()
        advanceDisplayGeneration(to: work.generation, flush: true)
        invalidateDecoderSession()
        formatDescription = nil

        do {
            let description = try Self.makeFormatDescription(work.configuration)
            let decoder = try makeDecompressionSession(
                formatDescription: description,
                generation: work.generation
            )
            formatDescription = description
            self.decoder = decoder
            pressure.record { $0.configurationsApplied += 1 }
        } catch {
            pressure.record { $0.configurationFailures += 1 }
            emitFailure(error)
        }
    }

    private func applyInvalidation(_ work: ScreenVideoIngressState.InvalidationWork) {
        dispatchPrecondition(condition: .onQueue(decodeQueue))
        activeGeneration = work.generation
        awaitingKeyframe = true
        consecutiveDecodeFailures = 0
        recoveryGate.reset()
        asynchronousStatusLock.withLock {
            asynchronousStatus = nil
            asynchronousSuccessGeneration = nil
        }
        cancelInFlightForTransition()
        advanceDisplayGeneration(to: work.generation, flush: true)
        invalidateDecoderSession()
        formatDescription = nil
    }

    private func cancelInFlightForTransition() {
        ingressLock.withLock {
            inFlightToken = nil
        }
    }

    private func processFrame(_ work: ScreenVideoIngressState.FrameWork) {
        dispatchPrecondition(condition: .onQueue(decodeQueue))
        dispatchPrecondition(condition: .notOnQueue(.main))

        guard work.generation == activeGeneration else {
            pressure.record { $0.decodeDroppedStaleConfiguration += 1 }
            return
        }

        if takeAsynchronousSuccess(for: work.generation) {
            consecutiveDecodeFailures = 0
        }
        if let status = takeAsynchronousStatus(for: work.generation) {
            do {
                try recover(from: .decoderStatus(status))
            } catch {
                emitFailure(error)
                return
            }
        }

        guard let formatDescription, let decoder else {
            pressure.record { $0.decodeDroppedAwaitingConfiguration += 1 }
            return
        }

        if work.dependencyBroken, !work.frame.keyframe {
            awaitingKeyframe = true
            pressure.record { $0.recoveryEvents += 1 }
        }
        if awaitingKeyframe, !work.frame.keyframe {
            pressure.record { $0.decodeDroppedAwaitingKeyframe += 1 }
            requestIDRIfDue()
            return
        }

        let sampleBuffer: CMSampleBuffer
        do {
            sampleBuffer = try Self.makeCompressedSample(
                frame: work.frame,
                formatDescription: formatDescription
            )
        } catch {
            pressure.record { $0.decodeFailedFrames += 1 }
            do {
                try recover(from: (error as? VideoRendererError) ?? .malformedFrame)
            } catch {
                emitFailure(error)
            }
            return
        }

        nextInFlightToken &+= 1
        let token = nextInFlightToken
        let frameContext = DecodeFrameContext(
            token: token,
            generation: work.generation,
            ingressNanoseconds: work.ingressNanoseconds
        )
        let frameRefcon = Unmanaged.passRetained(frameContext).toOpaque()
        ingressLock.withLock {
            inFlightToken = token
        }

        var flagsOut = VTDecodeInfoFlags()
        let status = VTDecompressionSessionDecodeFrame(
            decoder.session,
            sampleBuffer: sampleBuffer,
            flags: [._EnableAsynchronousDecompression],
            frameRefcon: frameRefcon,
            infoFlagsOut: &flagsOut
        )
        guard status == noErr else {
            Unmanaged<DecodeFrameContext>.fromOpaque(frameRefcon).release()
            clearInFlight(token: token)
            pressure.record { $0.decodeFailedFrames += 1 }
            do {
                try recover(from: .decoderStatus(status))
            } catch {
                emitFailure(error)
            }
            return
        }

        pressure.record { $0.decodeSubmittedFrames += 1 }
        if work.frame.keyframe {
            awaitingKeyframe = false
        }
    }

    private func recover(from error: VideoRendererError) throws {
        dispatchPrecondition(condition: .onQueue(decodeQueue))
        consecutiveDecodeFailures += 1
        awaitingKeyframe = true
        pressure.record { $0.recoveryEvents += 1 }
        requestIDRIfDue()

        Self.logger.error(
            "video decode failure \(self.consecutiveDecodeFailures)/\(Self.maxConsecutiveDecodeFailures): \(error.localizedDescription, privacy: .public)"
        )

        guard let formatDescription else { throw error }
        invalidateDecoderSession()
        guard consecutiveDecodeFailures < Self.maxConsecutiveDecodeFailures else {
            throw error
        }
        do {
            decoder = try makeDecompressionSession(
                formatDescription: formatDescription,
                generation: activeGeneration
            )
            pressure.record { $0.recoveryDecoderRebuilds += 1 }
        } catch {
            throw error
        }
    }

    private func requestIDRIfDue() {
        dispatchPrecondition(condition: .onQueue(decodeQueue))
        if recoveryGate.shouldRequestIDR(
            nowNanoseconds: DispatchTime.now().uptimeNanoseconds
        ) {
            pressure.record { $0.recoveryIDRRequests += 1 }
            eventContinuation.yield(.requestIDR(
                configurationGeneration: activeGeneration
            ))
        } else {
            pressure.record { $0.recoveryIDRRequestsSuppressed += 1 }
        }
    }

    private func emitFailure(_ error: Error) {
        let message = (error as? LocalizedError)?.errorDescription
            ?? error.localizedDescription
        Self.logger.error("\(message, privacy: .public)")
        eventContinuation.yield(.failed(message))
    }

    // MARK: - VideoToolbox resources

    private final class DecoderCallbackContext: @unchecked Sendable {
        weak var renderer: H264VideoRenderer?
        let generation: UInt64

        init(renderer: H264VideoRenderer, generation: UInt64) {
            self.renderer = renderer
            self.generation = generation
        }
    }

    private final class DecodeFrameContext: @unchecked Sendable {
        let token: UInt64
        let generation: UInt64
        let ingressNanoseconds: UInt64

        init(
            token: UInt64,
            generation: UInt64,
            ingressNanoseconds: UInt64
        ) {
            self.token = token
            self.generation = generation
            self.ingressNanoseconds = ingressNanoseconds
        }
    }

    private struct DecoderResources: @unchecked Sendable {
        var session: VTDecompressionSession
        // Keeps outputDecompressionRefCon alive through wait + invalidation.
        var callbackContext: DecoderCallbackContext
    }

    private func makeDecompressionSession(
        formatDescription description: CMVideoFormatDescription,
        generation: UInt64
    ) throws -> DecoderResources {
        dispatchPrecondition(condition: .onQueue(decodeQueue))
        let callbackContext = DecoderCallbackContext(
            renderer: self,
            generation: generation
        )
        var callback = VTDecompressionOutputCallbackRecord(
            decompressionOutputCallback: Self.outputCallback,
            decompressionOutputRefCon: Unmanaged.passUnretained(callbackContext)
                .toOpaque()
        )
        var session: VTDecompressionSession?
        let status = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: description,
            decoderSpecification: nil,
            imageBufferAttributes: [
                kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                kCVPixelBufferMetalCompatibilityKey: true,
            ] as CFDictionary,
            outputCallback: &callback,
            decompressionSessionOut: &session
        )
        guard status == noErr, let session else {
            throw VideoRendererError.decoder("session creation status \(status)")
        }
        return DecoderResources(session: session, callbackContext: callbackContext)
    }

    private func invalidateDecoderSession() {
        dispatchPrecondition(condition: .onQueue(decodeQueue))
        guard let decoder else { return }
        self.decoder = nil
        VTDecompressionSessionWaitForAsynchronousFrames(decoder.session)
        VTDecompressionSessionInvalidate(decoder.session)
    }

    private static func makeFormatDescription(
        _ configuration: VideoConfiguration
    ) throws -> CMVideoFormatDescription {
        dispatchPrecondition(condition: .notOnQueue(.main))
        // H.264 ships SPS+PPS; HEVC ships VPS+SPS+PPS.
        let requiredSets = configuration.codec == .hevc ? 3 : 2
        guard configuration.parameterSets.count >= requiredSets,
              configuration.parameterSets.allSatisfy({ !$0.isEmpty })
        else {
            throw VideoRendererError.invalidParameterSets
        }

        let sets = configuration.parameterSets.map([UInt8].init)
        var description: CMFormatDescription?
        let status = withUnsafeParameterSets(sets) { pointers, sizes in
            pointers.withUnsafeBufferPointer { pointerBuffer in
                sizes.withUnsafeBufferPointer { sizeBuffer in
                    switch configuration.codec {
                    case .h264:
                        return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: pointers.count,
                            parameterSetPointers: pointerBuffer.baseAddress!,
                            parameterSetSizes: sizeBuffer.baseAddress!,
                            nalUnitHeaderLength: 4,
                            formatDescriptionOut: &description
                        )
                    case .hevc:
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: pointers.count,
                            parameterSetPointers: pointerBuffer.baseAddress!,
                            parameterSetSizes: sizeBuffer.baseAddress!,
                            nalUnitHeaderLength: 4,
                            extensions: nil,
                            formatDescriptionOut: &description
                        )
                    }
                }
            }
        }
        guard status == noErr, let description else {
            throw VideoRendererError.decoder("format description status \(status)")
        }
        return description
    }

    /// Pins every parameter set in memory at once while CoreMedia reads it.
    private static func withUnsafeParameterSets<R>(
        _ sets: [[UInt8]],
        _ body: ([UnsafePointer<UInt8>], [Int]) -> R
    ) -> R {
        func recurse(
            _ remaining: ArraySlice<[UInt8]>,
            _ pointers: [UnsafePointer<UInt8>],
            _ sizes: [Int]
        ) -> R {
            guard let first = remaining.first else { return body(pointers, sizes) }
            return first.withUnsafeBufferPointer { buffer in
                recurse(
                    remaining.dropFirst(),
                    pointers + [buffer.baseAddress!],
                    sizes + [buffer.count]
                )
            }
        }
        return recurse(sets[...], [], [])
    }

    private static func makeCompressedSample(
        frame: VideoFrame,
        formatDescription: CMVideoFormatDescription
    ) throws -> CMSampleBuffer {
        dispatchPrecondition(condition: .notOnQueue(.main))
        let avcc = try annexBToAVCC(frame.data)
        var blockBuffer: CMBlockBuffer?
        var status = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: avcc.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: avcc.count,
            flags: 0,
            blockBufferOut: &blockBuffer
        )
        guard status == kCMBlockBufferNoErr, let blockBuffer else {
            throw VideoRendererError.decoder("block buffer status \(status)")
        }
        status = avcc.withUnsafeBytes {
            CMBlockBufferReplaceDataBytes(
                with: $0.baseAddress!,
                blockBuffer: blockBuffer,
                offsetIntoDestination: 0,
                dataLength: avcc.count
            )
        }
        guard status == kCMBlockBufferNoErr else {
            throw VideoRendererError.decoder("copy status \(status)")
        }

        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(
                value: CMTimeValue(frame.ptsMicros),
                timescale: 1_000_000
            ),
            decodeTimeStamp: .invalid
        )
        var sampleSize = avcc.count
        var sampleBuffer: CMSampleBuffer?
        status = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: formatDescription,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard status == noErr, let sampleBuffer else {
            throw VideoRendererError.decoder("sample buffer status \(status)")
        }
        if frame.keyframe {
            markKeyframeAttachment(sampleBuffer)
        }
        return sampleBuffer
    }

    static func markKeyframeAttachment(_ sampleBuffer: CMSampleBuffer) {
        guard
            let attachments = CMSampleBufferGetSampleAttachmentsArray(
                sampleBuffer,
                createIfNecessary: true
            ) as NSArray?,
            let first = attachments.firstObject as? NSMutableDictionary
        else { return }
        first[kCMSampleAttachmentKey_NotSync] = kCFBooleanFalse
    }

    private static let outputCallback: VTDecompressionOutputCallback = {
        outputRefcon,
        sourceFrameRefcon,
        status,
        infoFlags,
        imageBuffer,
        presentationTimeStamp,
        _
        in
        guard let outputRefcon, let sourceFrameRefcon else { return }
        let callback = Unmanaged<DecoderCallbackContext>
            .fromOpaque(outputRefcon)
            .takeUnretainedValue()
        let frame = Unmanaged<DecodeFrameContext>
            .fromOpaque(sourceFrameRefcon)
            .takeRetainedValue()
        callback.renderer?.handleDecodeOutput(
            status: status,
            infoFlags: infoFlags,
            imageBuffer: imageBuffer,
            presentationTime: presentationTimeStamp,
            callbackGeneration: callback.generation,
            frame: frame
        )
    }

    private func handleDecodeOutput(
        status: OSStatus,
        infoFlags: VTDecodeInfoFlags,
        imageBuffer: CVImageBuffer?,
        presentationTime: CMTime,
        callbackGeneration: UInt64,
        frame: DecodeFrameContext
    ) {
        dispatchPrecondition(condition: .notOnQueue(.main))
        defer { completeDecode(token: frame.token) }

        guard callbackGeneration == frame.generation else {
            pressure.record { $0.decodeDroppedStaleConfiguration += 1 }
            return
        }
        let decodeLatencyMicros = Self.elapsedMicros(
            since: frame.ingressNanoseconds
        )
        pressure.record {
            $0.decodeLatencyMicrosTotal += decodeLatencyMicros
            $0.decodeLatencyMicrosMax = max(
                $0.decodeLatencyMicrosMax,
                decodeLatencyMicros
            )
            $0.decodeLatencySamples += 1
        }
        guard status == noErr else {
            pressure.record { $0.decodeFailedFrames += 1 }
            scheduleRecovery(
                from: .decoderStatus(status),
                generation: frame.generation
            )
            return
        }
        let frameWasDropped = infoFlags.rawValue & (1 << 1) != 0
        guard !frameWasDropped, let imageBuffer else {
            pressure.record { $0.decodeFailedFrames += 1 }
            scheduleRecovery(
                from: .decoder("VideoToolbox dropped the decoded frame"),
                generation: frame.generation
            )
            return
        }
        noteAsynchronousDecodeSuccess(generation: frame.generation)
        guard let sample = Self.makeDisplaySample(
            imageBuffer,
            presentationTime: presentationTime,
            generation: frame.generation,
            ingressNanoseconds: frame.ingressNanoseconds
        ) else {
            pressure.record { $0.displayFailedFrames += 1 }
            return
        }
        pressure.record { $0.displayProducedFrames += 1 }
        offerDisplay(sample)
    }

    private func scheduleRecovery(
        from error: VideoRendererError,
        generation: UInt64
    ) {
        decodeQueue.async { [weak self] in
            guard let self, self.activeGeneration == generation else { return }
            do {
                try self.recover(from: error)
            } catch {
                self.emitFailure(error)
            }
        }
    }

    private static func makeDisplaySample(
        _ imageBuffer: CVImageBuffer,
        presentationTime: CMTime,
        generation: UInt64,
        ingressNanoseconds: UInt64
    ) -> SendableSampleBuffer? {
        dispatchPrecondition(condition: .notOnQueue(.main))
        var format: CMVideoFormatDescription?
        guard
            CMVideoFormatDescriptionCreateForImageBuffer(
                allocator: kCFAllocatorDefault,
                imageBuffer: imageBuffer,
                formatDescriptionOut: &format
            ) == noErr,
            let format
        else { return nil }

        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: presentationTime,
            decodeTimeStamp: .invalid
        )
        var sample: CMSampleBuffer?
        guard
            CMSampleBufferCreateReadyWithImageBuffer(
                allocator: kCFAllocatorDefault,
                imageBuffer: imageBuffer,
                formatDescription: format,
                sampleTiming: &timing,
                sampleBufferOut: &sample
            ) == noErr,
            let sample
        else { return nil }
        markDisplayImmediately(sample)
        return SendableSampleBuffer(
            sample,
            generation: generation,
            ingressNanoseconds: ingressNanoseconds
        )
    }

    private static func markDisplayImmediately(_ sampleBuffer: CMSampleBuffer) {
        guard
            let attachments = CMSampleBufferGetSampleAttachmentsArray(
                sampleBuffer,
                createIfNecessary: true
            ) as NSArray?,
            let first = attachments.firstObject as? NSMutableDictionary
        else { return }
        first[kCMSampleAttachmentKey_DisplayImmediately] = kCFBooleanTrue
    }

    private static func elapsedMicros(since startNanoseconds: UInt64) -> UInt64 {
        let now = DispatchTime.now().uptimeNanoseconds
        guard now >= startNanoseconds else { return 0 }
        return (now - startNanoseconds) / 1_000
    }

    func noteAsynchronousDecodeStatus(
        _ status: OSStatus,
        generation: UInt64? = nil
    ) {
        let generation = generation ?? ingressLock.withLock { ingress.generation }
        asynchronousStatusLock.withLock {
            asynchronousStatus = (generation, status)
        }
    }

    private func takeAsynchronousStatus(for generation: UInt64) -> OSStatus? {
        asynchronousStatusLock.withLock {
            guard let asynchronousStatus else { return nil }
            self.asynchronousStatus = nil
            guard asynchronousStatus.generation == generation else { return nil }
            return asynchronousStatus.status
        }
    }

    private func noteAsynchronousDecodeSuccess(generation: UInt64) {
        asynchronousStatusLock.withLock {
            asynchronousSuccessGeneration = generation
        }
    }

    private func takeAsynchronousSuccess(for generation: UInt64) -> Bool {
        asynchronousStatusLock.withLock {
            guard let asynchronousSuccessGeneration else { return false }
            self.asynchronousSuccessGeneration = nil
            return asynchronousSuccessGeneration == generation
        }
    }

    private func clearInFlight(token: UInt64) {
        ingressLock.withLock {
            if inFlightToken == token {
                inFlightToken = nil
            }
        }
    }

    private func completeDecode(token: UInt64) {
        var shouldSchedule = false
        ingressLock.withLock {
            guard inFlightToken == token else { return }
            inFlightToken = nil
            if !workerScheduled, ingress.hasControl || ingress.hasFrame {
                workerScheduled = true
                shouldSchedule = true
            }
        }
        if shouldSchedule {
            scheduleWorker()
        }
    }

    // MARK: - Main-thread display bridge

    private func advanceDisplayGeneration(to generation: UInt64, flush: Bool) {
        var droppedPending = false
        displayLock.withLock {
            displayGeneration = generation
            droppedPending = pendingDisplaySample != nil
            pendingDisplaySample = nil
            displayDrainScheduled = false
        }
        if droppedPending {
            pressure.record { $0.displayDroppedStaleFrames += 1 }
        }
        guard flush else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            displayLock.lock()
            defer { displayLock.unlock() }
            guard displayGeneration == generation, let displayLayer else { return }
            displayLayer.sampleBufferRenderer.flush(
                removingDisplayedImage: true,
                completionHandler: nil
            )
        }
    }

    private func offerDisplay(_ sample: SendableSampleBuffer) {
        var coalesced = false
        var stale = false
        var shouldSchedule = false
        displayLock.withLock {
            guard sample.generation == displayGeneration else {
                stale = true
                return
            }
            coalesced = pendingDisplaySample != nil
            pendingDisplaySample = sample
            if !displayDrainScheduled {
                displayDrainScheduled = true
                shouldSchedule = true
            }
        }
        if stale {
            pressure.record { $0.displayDroppedStaleFrames += 1 }
        }
        if coalesced {
            pressure.record { $0.displayCoalescedFrames += 1 }
        }
        if shouldSchedule {
            let generation = sample.generation
            DispatchQueue.main.async { [weak self] in
                self?.drainDisplayOnMain(generation: generation)
            }
        }
    }

    private func drainDisplayOnMain(generation: UInt64) {
        dispatchPrecondition(condition: .onQueue(.main))

        var enqueued = false
        var stale = false
        var backpressured = false
        var layerFailed = false
        var retry = false
        var enqueuedIngressNanoseconds: UInt64 = 0

        displayLock.lock()
        guard displayGeneration == generation else {
            displayLock.unlock()
            return
        }
        if let sample = pendingDisplaySample {
            if sample.generation != displayGeneration {
                pendingDisplaySample = nil
                displayDrainScheduled = false
                stale = true
            } else if let displayLayer {
                let sampleRenderer = displayLayer.sampleBufferRenderer
                if sampleRenderer.status == .failed {
                    sampleRenderer.flush()
                    layerFailed = true
                }
                if sampleRenderer.isReadyForMoreMediaData {
                    pendingDisplaySample = nil
                    displayDrainScheduled = false
                    sampleRenderer.enqueue(sample.value)
                    enqueued = true
                    enqueuedIngressNanoseconds = sample.ingressNanoseconds
                } else {
                    if !sample.backpressureRecorded {
                        sample.backpressureRecorded = true
                        backpressured = true
                    }
                    retry = true
                }
            } else {
                // Retain the latest sample until a surface attaches.
                displayDrainScheduled = false
            }
        } else {
            displayDrainScheduled = false
        }
        displayLock.unlock()

        if enqueued {
            let displayLatencyMicros = Self.elapsedMicros(
                since: enqueuedIngressNanoseconds
            )
            pressure.record {
                $0.displayEnqueuedFrames += 1
                $0.displayLatencyMicrosMax = max(
                    $0.displayLatencyMicrosMax,
                    displayLatencyMicros
                )
            }
        }
        if stale {
            pressure.record { $0.displayDroppedStaleFrames += 1 }
        }
        if backpressured {
            pressure.record { $0.displayBackpressuredFrames += 1 }
        }
        if layerFailed {
            pressure.record { $0.displayLayerFlushes += 1 }
        }
        if retry {
            DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(8)) {
                [weak self] in
                self?.drainDisplayOnMain(generation: generation)
            }
        }
    }
}

extension H264VideoRenderer {
    /// Decodes a standalone `CaptureScreenFrame` still with a throwaway
    /// session. Blocks on VideoToolbox, so callers stay off the main thread.
    static func decodeStill(_ snapshot: ScreenSnapshot) throws -> CGImage {
        dispatchPrecondition(condition: .notOnQueue(.main))
        guard let data = Data(base64Encoded: snapshot.data) else {
            throw VideoRendererError.malformedFrame
        }
        let configuration = VideoConfiguration(
            width: snapshot.width,
            height: snapshot.height,
            fps: 0,
            parameterSets: snapshot.parameterSets.compactMap { Data(base64Encoded: $0) },
            codec: snapshot.codec == "hevc" ? .hevc : .h264
        )
        let description = try makeFormatDescription(configuration)
        let sample = try makeCompressedSample(
            frame: VideoFrame(frameId: 0, ptsMicros: 0, keyframe: true, data: data),
            formatDescription: description
        )
        var session: VTDecompressionSession?
        var status = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: description,
            decoderSpecification: nil,
            imageBufferAttributes: [
                kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
            ] as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &session
        )
        guard status == noErr, let session else {
            throw VideoRendererError.decoder("session creation status \(status)")
        }
        defer { VTDecompressionSessionInvalidate(session) }

        let output = StillDecodeOutput()
        status = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sample,
            flags: [],
            infoFlagsOut: nil
        ) { callbackStatus, _, imageBuffer, _, _ in
            output.status = callbackStatus
            output.image = imageBuffer
        }
        VTDecompressionSessionWaitForAsynchronousFrames(session)
        guard status == noErr else { throw VideoRendererError.decoderStatus(status) }
        guard output.status == noErr, let pixels = output.image else {
            throw VideoRendererError.decoderStatus(output.status)
        }
        var image: CGImage?
        status = VTCreateCGImageFromCVPixelBuffer(pixels, options: nil, imageOut: &image)
        guard status == noErr, let image else {
            throw VideoRendererError.decoder("image conversion status \(status)")
        }
        return image
    }
}

/// Written by the decode handler before `WaitForAsynchronousFrames` returns.
private final class StillDecodeOutput: @unchecked Sendable {
    var status: OSStatus = noErr
    var image: CVImageBuffer?
}

private final class SendableSampleBuffer: @unchecked Sendable {
    let value: CMSampleBuffer
    let generation: UInt64
    let ingressNanoseconds: UInt64
    var backpressureRecorded = false

    init(
        _ value: CMSampleBuffer,
        generation: UInt64,
        ingressNanoseconds: UInt64
    ) {
        self.value = value
        self.generation = generation
        self.ingressNanoseconds = ingressNanoseconds
    }
}

func annexBToAVCC(_ bytes: Data) throws -> Data {
    let values = [UInt8](bytes)
    var starts: [(offset: Int, prefix: Int)] = []
    var index = 0
    while index + 3 <= values.count {
        if index + 4 <= values.count,
           values[index] == 0, values[index + 1] == 0,
           values[index + 2] == 0, values[index + 3] == 1 {
            starts.append((index, 4))
            index += 4
        } else if values[index] == 0, values[index + 1] == 0, values[index + 2] == 1 {
            starts.append((index, 3))
            index += 3
        } else {
            index += 1
        }
    }
    guard !starts.isEmpty else { throw VideoRendererError.malformedFrame }

    var output = Data()
    for (position, start) in starts.enumerated() {
        let nalStart = start.offset + start.prefix
        let nalEnd = position + 1 < starts.count ? starts[position + 1].offset : values.count
        guard nalEnd > nalStart, nalEnd - nalStart <= Int(UInt32.max) else {
            throw VideoRendererError.malformedFrame
        }
        var length = UInt32(nalEnd - nalStart).bigEndian
        withUnsafeBytes(of: &length) { output.append(contentsOf: $0) }
        output.append(contentsOf: values[nalStart..<nalEnd])
    }
    return output
}
