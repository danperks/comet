import XCTest
@testable import Zeron

final class ScreenVideoPipelineTests: XCTestCase {
    private func configuration(width: UInt32 = 1) -> VideoConfiguration {
        VideoConfiguration(
            width: width,
            height: 1,
            fps: 30,
            parameterSets: [Data([0x67]), Data([0x68])]
        )
    }

    private func frame(_ id: UInt64, keyframe: Bool = false) -> VideoFrame {
        VideoFrame(
            frameId: id,
            ptsMicros: id * 1_000,
            keyframe: keyframe,
            data: Data([0, 0, 0, 1, keyframe ? 0x65 : 0x41])
        )
    }

    func testLatestFrameSlotCoalescesAndMarksBrokenDependency() {
        var state = ScreenVideoIngressState()
        XCTAssertEqual(state.enqueueConfiguration(configuration()).generation, 1)
        XCTAssertEqual(
            state.enqueueFrame(frame(1), nowNanoseconds: 10),
            .queued
        )
        XCTAssertEqual(
            state.enqueueFrame(frame(2), nowNanoseconds: 20),
            .replacedPending
        )
        XCTAssertEqual(state.pendingFrameDepth, 1)

        guard case let .configuration(config)? = state.popControl() else {
            return XCTFail("configuration must stay ahead of frames")
        }
        XCTAssertEqual(config.generation, 1)

        guard case let .frame(latest)? = state.popFrame() else {
            return XCTFail("latest frame should remain queued")
        }
        XCTAssertEqual(latest.frame.frameId, 2)
        XCTAssertEqual(latest.generation, 1)
        XCTAssertEqual(latest.ingressNanoseconds, 20)
        XCTAssertTrue(latest.dependencyBroken)
        XCTAssertEqual(state.pendingFrameDepth, 0)
    }

    func testPendingKeyframeIsNotDisplacedByDelta() {
        var state = ScreenVideoIngressState()
        _ = state.enqueueConfiguration(configuration())
        XCTAssertEqual(state.enqueueFrame(frame(10, keyframe: true)), .queued)
        XCTAssertEqual(
            state.enqueueFrame(frame(11)),
            .droppedToPreserveKeyframe
        )
        _ = state.popControl()

        guard case let .frame(keyframe)? = state.popFrame() else {
            return XCTFail("keyframe should remain queued")
        }
        XCTAssertEqual(keyframe.frame.frameId, 10)
        XCTAssertTrue(keyframe.frame.keyframe)
        XCTAssertTrue(
            keyframe.dependencyBroken,
            "the dropped post-keyframe delta breaks subsequent delta dependencies"
        )
    }

    func testFrameIdGapBreaksDeltaDependencyUntilKeyframe() {
        var state = ScreenVideoIngressState()
        _ = state.enqueueConfiguration(configuration())
        XCTAssertEqual(state.enqueueFrame(frame(1, keyframe: true)), .queued)
        _ = state.popControl()
        _ = state.popFrame()

        XCTAssertEqual(state.enqueueFrame(frame(3)), .queued)
        guard case let .frame(gapped)? = state.popFrame() else {
            return XCTFail("gapped frame should remain observable for recovery")
        }
        XCTAssertTrue(gapped.dependencyBroken)

        XCTAssertEqual(state.enqueueFrame(frame(4, keyframe: true)), .queued)
        guard case let .frame(keyframe)? = state.popFrame() else {
            return XCTFail("keyframe should restore the dependency chain")
        }
        XCTAssertFalse(keyframe.dependencyBroken)
    }

    func testConfigurationsRemainOrderedAndAdvanceGeneration() {
        var state = ScreenVideoIngressState()
        let first = state.enqueueConfiguration(configuration(width: 100))
        XCTAssertEqual(state.enqueueFrame(frame(1)), .queued)
        let second = state.enqueueConfiguration(configuration(width: 200))
        XCTAssertTrue(second.droppedPendingFrame)
        XCTAssertEqual(state.enqueueFrame(frame(2, keyframe: true)), .queued)

        XCTAssertEqual(first.generation, 1)
        XCTAssertEqual(second.generation, 2)

        guard case let .configuration(firstWork)? = state.popControl(),
              case let .configuration(secondWork)? = state.popControl(),
              case let .frame(frameWork)? = state.popFrame()
        else {
            return XCTFail("expected two configurations followed by one frame")
        }
        XCTAssertEqual(firstWork.configuration.width, 100)
        XCTAssertEqual(firstWork.generation, 1)
        XCTAssertEqual(secondWork.configuration.width, 200)
        XCTAssertEqual(secondWork.generation, 2)
        XCTAssertEqual(frameWork.generation, 2)
        XCTAssertEqual(frameWork.frame.frameId, 2)
        XCTAssertFalse(frameWork.dependencyBroken)

        XCTAssertEqual(state.enqueueInvalidation().generation, 3)
    }

    func testPressureMetricsDrainCountersButKeepSnapshots() {
        let metrics = ScreenVideoPressureAccumulator()
        metrics.record {
            $0.ingressReceivedFrames = 4
            $0.ingressCoalescedFrames = 2
            $0.decodeDroppedAwaitingKeyframe = 1
            $0.decodeLatencyMicrosTotal = 450
            $0.decodeLatencyMicrosMax = 300
            $0.decodeLatencySamples = 2
            $0.displayBackpressuredFrames = 3
            $0.recoveryEvents = 1
            $0.recoveryIDRRequests = 1
        }

        let first = metrics.drain(
            configurationGeneration: 7,
            ingressQueueDepth: 1,
            decodeInFlightDepth: 1,
            displayQueueDepth: 0
        )
        XCTAssertEqual(first.ingressReceivedFrames, 4)
        XCTAssertEqual(first.ingressDroppedFrames, 2)
        XCTAssertEqual(first.decodeDroppedFrames, 1)
        XCTAssertEqual(first.decodeLatencyMicrosAverage, 225)
        XCTAssertEqual(first.decodeLatencyMicrosMax, 300)
        XCTAssertEqual(first.displayBackpressuredFrames, 3)
        XCTAssertEqual(first.recoveryEvents, 1)
        XCTAssertEqual(first.recoveryIDRRequests, 1)
        XCTAssertEqual(first.configurationGeneration, 7)
        XCTAssertEqual(first.ingressQueueDepth, 1)
        XCTAssertEqual(first.decodeInFlightDepth, 1)
        XCTAssertEqual(first.displayQueueDepth, 0)

        let second = metrics.drain(
            configurationGeneration: 8,
            ingressQueueDepth: 0,
            decodeInFlightDepth: 0,
            displayQueueDepth: 1
        )
        XCTAssertEqual(second.ingressReceivedFrames, 0)
        XCTAssertEqual(second.recoveryEvents, 0)
        XCTAssertEqual(second.configurationGeneration, 8)
        XCTAssertEqual(second.displayQueueDepth, 1)
    }

    func testRecoveryIDRRequestsObserveCooldown() {
        var gate = ScreenVideoRecoveryGate(cooldownNanoseconds: 100)
        XCTAssertTrue(gate.shouldRequestIDR(nowNanoseconds: 1_000))
        XCTAssertFalse(gate.shouldRequestIDR(nowNanoseconds: 1_099))
        XCTAssertTrue(gate.shouldRequestIDR(nowNanoseconds: 1_100))
        gate.reset()
        XCTAssertTrue(gate.shouldRequestIDR(nowNanoseconds: 1_101))
    }

    func testAnnexBConversionHandlesThreeAndFourByteStartCodes() throws {
        let annexB = Data([
            0, 0, 0, 1, 0x65, 0xAA,
            0, 0, 1, 0x41, 0xBB, 0xCC,
        ])
        XCTAssertEqual(
            try annexBToAVCC(annexB),
            Data([
                0, 0, 0, 2, 0x65, 0xAA,
                0, 0, 0, 3, 0x41, 0xBB, 0xCC,
            ])
        )
    }

    func testAnnexBConversionRejectsMalformedFrames() {
        XCTAssertThrowsError(try annexBToAVCC(Data([0x65, 0xAA])))
        XCTAssertThrowsError(try annexBToAVCC(Data([0, 0, 0, 1])))
    }
}
