import XCTest
@testable import Zeron

final class ScreenWireFeedbackTests: XCTestCase {
    func testExtendedFeedbackRoundTrip() throws {
        let feedback = ScreenWire.Feedback(
            intervalMillis: 1_000,
            framesComplete: 58,
            framesDropped: 2,
            staleFragments: 5,
            keyframesSeen: 1,
            reportId: 7,
            inflightFrames: 1,
            decodeDropped: 3,
            renderDropped: 4,
            queueDropped: 5,
            decodeLatencyMicros: 42_000,
            rttMicros: 31_000
        )

        XCTAssertEqual(ScreenWire.Feedback.decode(feedback.encode())?.reportId, 7)
        XCTAssertEqual(ScreenWire.Feedback.decode(feedback.encode())?.renderDropped, 4)
        XCTAssertEqual(ScreenWire.Feedback.decode(feedback.encode())?.rttMicros, 31_000)
    }

    func testLegacyFeedbackDefaultsNewPressureSignals() throws {
        let extended = ScreenWire.Feedback(
            intervalMillis: 1_000,
            framesComplete: 30,
            framesDropped: 1,
            staleFragments: 2,
            keyframesSeen: 1,
            reportId: 9,
            renderDropped: 4
        ).encode()
        let legacy = Data(extended.prefix(21))
        let decoded = try XCTUnwrap(ScreenWire.Feedback.decode(legacy))

        XCTAssertEqual(decoded.framesComplete, 30)
        XCTAssertEqual(decoded.framesDropped, 1)
        XCTAssertEqual(decoded.reportId, 0)
        XCTAssertEqual(decoded.renderDropped, 0)
        XCTAssertNil(decoded.rttMicros)
    }

    func testPingAndPongRoundTrip() {
        XCTAssertEqual(
            ScreenWire.Probe.decode(ScreenWire.Probe.ping(42).encode()),
            .ping(42)
        )
        XCTAssertEqual(
            ScreenWire.Probe.decode(ScreenWire.Probe.pong(UInt64.max).encode()),
            .pong(UInt64.max)
        )
        XCTAssertEqual(
            ScreenWire.Probe.decode(ScreenWire.Probe.configAck.encode()),
            .configAck
        )
        XCTAssertEqual(
            ScreenWire.Probe.decode(ScreenWire.Probe.inputAck(9).encode()),
            .inputAck(9)
        )
        XCTAssertEqual(
            ScreenWire.Probe.decode(ScreenWire.Probe.keyframeAck(10).encode()),
            .keyframeAck(10)
        )
    }

    func testCursorPositionRidesItsOwnDatagramTag() {
        let cursor = ScreenWire.CursorPosition(x: 1_920, y: 1_080, visible: true)
        let encoded = cursor.encode()
        XCTAssertEqual(encoded.first, ScreenWire.tagCursorPosition)
        XCTAssertEqual(ScreenWire.CursorPosition.decode(encoded), cursor)
        // Not a probe, not a fragment, and never a control message: an older
        // viewer that lacks the tag drops the datagram instead of closing.
        XCTAssertNil(ScreenWire.Probe.decode(encoded))
        XCTAssertNil(ScreenWire.VideoFragment.decode(encoded))
        XCTAssertNil(ScreenWire.ControlMessage.decode(encoded))
    }

    func testRelayFramingMatchesTheEngine() {
        let hello = ScreenWire.RelayFrame.control(.hello(token: "tok")).encode()
        XCTAssertEqual(hello, Data([0x01, 5]) + Data("tok".utf8))
        guard case let .control(.hello(token))? = ScreenWire.RelayFrame.decode(hello) else {
            return XCTFail("hello did not round-trip")
        }
        XCTAssertEqual(token, "tok")

        let video = ScreenWire.RelayFrame.video(ScreenWire.RelayVideoFrame(
            frameId: 7, ptsMicros: 9, keyframe: true, codec: .hevc,
            width: 1_920, height: 1_080, data: Data([0, 0, 0, 1, 0x26])
        )).encode()
        XCTAssertEqual(video.count, ScreenWire.relayVideoHeaderLength + 5)
        XCTAssertEqual(Array(video.prefix(19)), [3, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 9, 1, 2])
        guard case let .video(frame)? = ScreenWire.RelayFrame.decode(video) else {
            return XCTFail("video did not round-trip")
        }
        XCTAssertEqual(frame.frameId, 7)
        XCTAssertTrue(frame.keyframe)
        XCTAssertEqual(frame.width, 1_920)
        XCTAssertEqual(frame.data, Data([0, 0, 0, 1, 0x26]))

        let ping = ScreenWire.RelayFrame.datagram(ScreenWire.Probe.ping(3).encode()).encode()
        guard case let .datagram(body)? = ScreenWire.RelayFrame.decode(ping) else {
            return XCTFail("datagram did not round-trip")
        }
        XCTAssertEqual(ScreenWire.Probe.decode(body), .ping(3))

        guard case let .presence(viewers)? = ScreenWire.RelayFrame.decode(Data([0x10, 0, 0, 0, 2]))
        else { return XCTFail("presence did not decode") }
        XCTAssertEqual(viewers, 2)
        XCTAssertNil(ScreenWire.RelayFrame.decode(Data([0x10, 0, 0])))
        XCTAssertNil(ScreenWire.RelayFrame.decode(Data([0x03, 0, 1])))
    }

    func testInputBatchIdentifiesReleaseEdgesForRedundantDelivery() {
        XCTAssertFalse(ScreenWire.InputBatch(
            sequence: 1,
            events: [.pointerMove(x: 0.5, y: 0.5)]
        ).containsRelease)
        XCTAssertTrue(ScreenWire.InputBatch(
            sequence: 2,
            events: [.key(keycode: 0x00, pressed: false, modifiers: [])]
        ).containsRelease)
    }

    func testInputReleaseRetriesUntilHostAcknowledgesSequence() {
        let reliability = InputReliabilityBox()
        for sequence in [UInt64(4), 5] {
            let batch = ScreenWire.InputBatch(
                sequence: sequence,
                events: [.key(keycode: 0x00, pressed: false, modifiers: [])]
            )
            reliability.track(batch, encoded: batch.encode())
        }
        XCTAssertEqual(reliability.retries().count, 2)
        reliability.acknowledge(4)
        XCTAssertEqual(reliability.retries().count, 1)
        reliability.acknowledge(5)
        XCTAssertTrue(reliability.retries().isEmpty)
    }

    func testAgedPartialCanBeAbandonedForKeyframeRecovery() {
        let reassembler = ScreenWire.Reassembler()
        let first = ScreenWire.VideoFragment(
            frameId: 7,
            ptsMicros: 0,
            keyframe: true,
            fragmentIndex: 0,
            fragmentCount: 2,
            payload: Data([1])
        )
        let late = ScreenWire.VideoFragment(
            frameId: 7,
            ptsMicros: 0,
            keyframe: true,
            fragmentIndex: 1,
            fragmentCount: 2,
            payload: Data([2])
        )
        XCTAssertNil(reassembler.accept(first))
        XCTAssertTrue(reassembler.abandonInflight())
        XCTAssertNil(reassembler.accept(late))
        let next = ScreenWire.VideoFragment(
            frameId: 8,
            ptsMicros: 1,
            keyframe: true,
            fragmentIndex: 0,
            fragmentCount: 1,
            payload: Data([3])
        )
        XCTAssertEqual(reassembler.accept(next)?.frameId, 8)
        XCTAssertEqual(reassembler.takeKeyframeAck(), 8)
        XCTAssertNil(reassembler.accept(next))
        XCTAssertEqual(reassembler.takeKeyframeAck(), 8)
    }

    func testWholeFrameGapGatesDeltasUntilKeyframe() {
        let reassembler = ScreenWire.Reassembler()
        let first = ScreenWire.VideoFragment(
            frameId: 1, ptsMicros: 0, keyframe: true,
            fragmentIndex: 0, fragmentCount: 1, payload: Data([1])
        )
        XCTAssertEqual(reassembler.accept(first)?.frameId, 1)
        let delta = ScreenWire.VideoFragment(
            frameId: 3, ptsMicros: 1, keyframe: false,
            fragmentIndex: 0, fragmentCount: 1, payload: Data([2])
        )
        XCTAssertNil(reassembler.accept(delta))
        XCTAssertTrue(reassembler.takeKeyframeRequest())
        let recovery = ScreenWire.VideoFragment(
            frameId: 4, ptsMicros: 2, keyframe: true,
            fragmentIndex: 0, fragmentCount: 1, payload: Data([3])
        )
        XCTAssertEqual(reassembler.accept(recovery)?.frameId, 4)
    }

    func testDeltasWaitBehindAnIncompleteKeyframe() {
        let reassembler = ScreenWire.Reassembler()
        func fragment(_ id: UInt64, key: Bool, _ index: UInt16, of count: UInt16)
            -> ScreenWire.VideoFragment {
            ScreenWire.VideoFragment(
                frameId: id, ptsMicros: id, keyframe: key,
                fragmentIndex: index, fragmentCount: count, payload: Data([UInt8(id)])
            )
        }
        XCTAssertNil(reassembler.accept(fragment(1, key: true, 0, of: 2)))
        XCTAssertNil(reassembler.accept(fragment(2, key: false, 0, of: 1)))
        XCTAssertNil(reassembler.accept(fragment(3, key: false, 0, of: 1)))
        XCTAssertEqual(reassembler.inflightFrames, 3)
        XCTAssertEqual(reassembler.accept(fragment(1, key: true, 1, of: 2))?.frameId, 1)
        XCTAssertEqual(reassembler.nextReady()?.frameId, 2)
        XCTAssertEqual(reassembler.nextReady()?.frameId, 3)
        XCTAssertNil(reassembler.nextReady())
        XCTAssertEqual(reassembler.framesComplete, 3)
        XCTAssertEqual(reassembler.framesDropped, 0)
    }

    func testKeyframeRequestsArePacedNotRepeatedPerDelta() {
        let reassembler = ScreenWire.Reassembler()
        let ms = { (value: Int64) in Duration.milliseconds(value) }
        // Attach: nothing decodable yet.
        XCTAssertTrue(reassembler.pollKeyframeRequest(now: ms(0), rtt: nil))
        for id in UInt64(1)...5 {
            _ = reassembler.accept(ScreenWire.VideoFragment(
                frameId: id, ptsMicros: id, keyframe: false,
                fragmentIndex: 0, fragmentCount: 1, payload: Data([1])
            ))
            XCTAssertFalse(reassembler.pollKeyframeRequest(now: ms(Int64(id) * 16), rtt: nil))
        }
        XCTAssertEqual(reassembler.framesDiscarded, 5)
        XCTAssertEqual(reassembler.framesDropped, 0)
        XCTAssertFalse(reassembler.pollKeyframeRequest(now: ms(300), rtt: nil))
        XCTAssertTrue(reassembler.pollKeyframeRequest(now: ms(350), rtt: nil))
        // A slow path waits longer before asking again.
        XCTAssertFalse(reassembler.pollKeyframeRequest(now: ms(900), rtt: ms(400)))
        XCTAssertTrue(reassembler.pollKeyframeRequest(now: ms(1_150), rtt: ms(400)))
    }

    func testMediaMailboxKeepsTheDeltasBehindAPendingKeyframe() async throws {
        let mailbox = ScreenMediaMailbox()
        mailbox.yield(.config(VideoConfiguration(
            width: 100, height: 100, fps: 30, parameterSets: []
        )))
        guard case .config = try await mailbox.next() else {
            return XCTFail("config first")
        }
        XCTAssertFalse(mailbox.yield(.frame(VideoFrame(
            frameId: 1, ptsMicros: 1, keyframe: true, data: Data([1])
        ))))
        XCTAssertFalse(mailbox.yield(.frame(VideoFrame(
            frameId: 2, ptsMicros: 2, keyframe: false, data: Data([2])
        ))))
        for expected in UInt64(1)...2 {
            guard case let .frame(frame) = try await mailbox.next() else {
                return XCTFail("frame \(expected)")
            }
            XCTAssertEqual(frame.frameId, expected)
        }
    }

    func testMediaMailboxPreservesControlAndCoalescesFrames() async throws {
        let mailbox = ScreenMediaMailbox()
        XCTAssertFalse(mailbox.yield(.frame(VideoFrame(
            frameId: 1, ptsMicros: 1, keyframe: false, data: Data([1])
        ))))
        mailbox.yield(.config(VideoConfiguration(
            width: 100, height: 100, fps: 30, parameterSets: []
        )))
        XCTAssertTrue(mailbox.yield(.frame(VideoFrame(
            frameId: 2, ptsMicros: 2, keyframe: false, data: Data([2])
        ))))

        guard case let .config(config) = try await mailbox.next() else {
            return XCTFail("control must be delivered before the pending frame")
        }
        XCTAssertEqual(config.width, 100)
        guard case let .frame(frame) = try await mailbox.next() else {
            return XCTFail("latest frame should remain")
        }
        XCTAssertEqual(frame.frameId, 2)
    }

    func testMediaMailboxReadRespondsToTaskCancellation() async {
        let mailbox = ScreenMediaMailbox()
        let reader = Task {
            try await mailbox.next()
        }
        await Task.yield()
        reader.cancel()
        do {
            _ = try await reader.value
            XCTFail("cancelled mailbox read should throw")
        } catch is CancellationError {
            // Expected.
        } catch {
            XCTFail("unexpected cancellation error: \(error)")
        }
    }
}
