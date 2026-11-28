import Foundation

/// Hand-mirror of `crates/screen-wire` — Zeron's binary screen-share wire
/// protocol. Every layout here must match the Rust side byte for byte; when
/// one changes, change both.
///
/// Datagrams (unreliable, latest-wins): video fragments, input batches, and
/// 1 Hz feedback. Control messages (reliable stream): config, keyframe
/// requests, goodbye/error. All integers big-endian.
enum ScreenWire {
    /// Whole-datagram budget, header included, for datagrams this viewer
    /// sends: within the QUIC minimum MTU. The host may fragment video up to
    /// 1350 bytes once the path allows it.
    static let maxDatagramLength = 1150
    /// Upper bound for one reassembled access unit; anything larger is corrupt.
    static let maxFrameLength = 8 * 1024 * 1024

    static let tagVideoFragment: UInt8 = 1
    static let tagInputBatch: UInt8 = 2
    static let tagFeedback: UInt8 = 3
    static let tagPing: UInt8 = 4
    static let tagPong: UInt8 = 5
    static let tagConfigAck: UInt8 = 6
    static let tagInputAck: UInt8 = 7
    static let tagKeyframeAck: UInt8 = 8
    static let tagCursorPosition: UInt8 = 9

    enum Codec: UInt8 {
        case h264 = 1
        case hevc = 2
    }

    // MARK: - Video fragments (host → viewer)

    /// Tag + frameId + pts + flags + index + count.
    static let videoFragmentHeaderLength = 1 + 8 + 8 + 1 + 2 + 2

    struct VideoFragment {
        var frameId: UInt64
        var ptsMicros: UInt64
        var keyframe: Bool
        var fragmentIndex: UInt16
        var fragmentCount: UInt16
        var payload: Data

        func encode() -> Data {
            var out = Data(capacity: ScreenWire.videoFragmentHeaderLength + payload.count)
            out.append(ScreenWire.tagVideoFragment)
            out.appendBigEndian(frameId)
            out.appendBigEndian(ptsMicros)
            out.append(keyframe ? 1 : 0)
            out.appendBigEndian(fragmentIndex)
            out.appendBigEndian(fragmentCount)
            out.append(payload)
            return out
        }

        static func decode(_ data: Data) -> VideoFragment? {
            var reader = WireReader(data)
            guard reader.u8() == ScreenWire.tagVideoFragment,
                  let frameId = reader.u64(),
                  let ptsMicros = reader.u64(),
                  let flags = reader.u8(),
                  let index = reader.u16(),
                  let count = reader.u16(),
                  count > 0, index < count
            else { return nil }
            return VideoFragment(
                frameId: frameId,
                ptsMicros: ptsMicros,
                keyframe: flags & 1 != 0,
                fragmentIndex: index,
                fragmentCount: count,
                payload: reader.rest()
            )
        }
    }

    /// Host → viewer: the authoritative pointer in encoded-frame pixels. A
    /// latest-wins datagram (tag 9) so a 60 Hz pointer never queues behind a
    /// keyframe on the control stream, and so viewers that predate it drop
    /// the unknown tag instead of closing the session.
    struct CursorPosition: Equatable {
        var x: UInt32
        var y: UInt32
        var visible: Bool

        func encode() -> Data {
            var out = Data(capacity: 10)
            out.append(ScreenWire.tagCursorPosition)
            out.appendBigEndian(x)
            out.appendBigEndian(y)
            out.append(visible ? 1 : 0)
            return out
        }

        static func decode(_ data: Data) -> CursorPosition? {
            var reader = WireReader(data)
            guard reader.u8() == ScreenWire.tagCursorPosition,
                  let x = reader.u32(), let y = reader.u32(),
                  let visible = reader.u8(), reader.isEmpty
            else { return nil }
            return CursorPosition(x: x, y: y, visible: visible != 0)
        }
    }

    /// A frame rebuilt from its fragments.
    struct AssembledFrame {
        var frameId: UInt64
        var ptsMicros: UInt64
        var keyframe: Bool
        var data: Data
    }

    /// Frames that may wait behind an incomplete keyframe (about a second at
    /// 60 fps) before it is given up on.
    static let maxPendingFrames = 64
    /// Floor for repeating an unanswered keyframe request; see
    /// `Reassembler.pollKeyframeRequest`.
    static let keyframeRequestInterval: Duration = .milliseconds(350)

    /// In-order reassembly, mirroring `Reassembler` in `video.rs`. Frames are
    /// handed out in `frameId` order and only when the decoder can use them:
    /// a keyframe, or the delta right after the last frame handed out.
    ///
    /// An incomplete delta is given up on as soon as a newer frame completes.
    /// An incomplete keyframe is kept (with the deltas that follow it) until
    /// it completes or a newer keyframe does: the host retransmits it until
    /// acked.
    final class Reassembler {
        private struct Partial {
            var frameId: UInt64
            var ptsMicros: UInt64
            var keyframe: Bool
            var slots: [Data?]
            var filled = 0
            var complete: Bool { filled == slots.count }
        }

        private enum Fate {
            case delivered, lost, discarded
        }

        /// Sorted by `frameId`.
        private var pending: [Partial] = []
        private var ready: [AssembledFrame] = []
        /// Newest frameId ever handed out or given up on; older fragments are stale.
        private var horizon: UInt64?
        private(set) var framesComplete: UInt64 = 0
        /// Frames lost in transit: never seen, or given up on incomplete.
        private(set) var framesDropped: UInt64 = 0
        private(set) var staleFragments: UInt64 = 0
        /// Deltas without a reference (the cost of an earlier loss, not more
        /// of it), kept out of `framesDropped`.
        private(set) var framesDiscarded: UInt64 = 0
        private(set) var awaitingKeyframe = true
        private var keyframeRequestPending = false
        private var lastKeyframeRequestAt: Duration?
        private var lastCompletedKeyframeId: UInt64?
        private var keyframeAckPending: UInt64?

        var inflightFrames: UInt32 { UInt32(clamping: pending.count) }

        /// Abandon every aged partial frame and advance the horizon so their
        /// late fragments cannot poison the next recovery keyframe.
        func abandonInflight() -> Bool {
            guard !pending.isEmpty else { return false }
            for partial in pending {
                retire(partial.frameId, keyframe: partial.keyframe, fate: .lost)
            }
            pending.removeAll()
            awaitingKeyframe = true
            keyframeRequestPending = true
            return true
        }

        /// Whether the decoder just lost its reference; once per loss.
        func takeKeyframeRequest() -> Bool {
            defer { keyframeRequestPending = false }
            return keyframeRequestPending
        }

        /// Whether to send a keyframe request now: at once when the decoder
        /// loses its reference, then at most every `max(2 × rtt, 350 ms)`
        /// while it still waits and no keyframe is arriving. `now` is any
        /// monotonic clock.
        func pollKeyframeRequest(now: Duration, rtt: Duration?) -> Bool {
            let due: Bool
            if keyframeRequestPending {
                keyframeRequestPending = false
                due = true
            } else if awaitingKeyframe, !pending.contains(where: \.keyframe) {
                let interval = max(
                    (rtt ?? .zero) * 2,
                    ScreenWire.keyframeRequestInterval
                )
                due = lastKeyframeRequestAt.map { now - $0 >= interval } ?? true
            } else {
                due = false
            }
            if due { lastKeyframeRequestAt = now }
            return due
        }

        func takeKeyframeAck() -> UInt64? {
            defer { keyframeAckPending = nil }
            return keyframeAckPending
        }

        /// Frames that became ready together with the one `accept` returned
        /// (deltas that were waiting behind a keyframe), oldest first.
        func nextReady() -> AssembledFrame? {
            ready.isEmpty ? nil : ready.removeFirst()
        }

        /// Feed one fragment; returns the oldest frame that is ready to
        /// decode. Drain the rest with `nextReady`.
        func accept(_ fragment: VideoFragment) -> AssembledFrame? {
            let worstCase = Int(fragment.fragmentCount) * ScreenWire.maxDatagramLength
            guard worstCase <= ScreenWire.maxFrameLength else { return nil }
            let frameId = fragment.frameId
            if let horizon, frameId <= horizon {
                if fragment.keyframe, lastCompletedKeyframeId == frameId {
                    keyframeAckPending = frameId
                }
                staleFragments += 1
                return nextReady()
            }
            let count = Int(fragment.fragmentCount)
            let at = pending.firstIndex { $0.frameId >= frameId } ?? pending.endIndex
            if at == pending.endIndex || pending[at].frameId != frameId {
                if !fragment.keyframe, awaitingKeyframe,
                   !pending[..<at].contains(where: \.keyframe) {
                    if pending.isEmpty {
                        retire(frameId, keyframe: false, fate: .discarded)
                    } else {
                        // A newer keyframe is on its way and supersedes it.
                        staleFragments += 1
                    }
                    return nextReady()
                }
                pending.insert(Partial(
                    frameId: frameId,
                    ptsMicros: fragment.ptsMicros,
                    keyframe: fragment.keyframe,
                    slots: Array(repeating: nil, count: count)
                ), at: at)
            }
            guard pending[at].slots.count == count else {
                pending.remove(at: at)
                return nextReady()
            }
            let index = Int(fragment.fragmentIndex)
            if pending[at].slots[index] == nil {
                pending[at].slots[index] = fragment.payload
                pending[at].filled += 1
            }
            drain()
            return nextReady()
        }

        /// Hand out, hold, or give up on frames from the oldest pending one.
        private func drain() {
            while let head = pending.first {
                if head.complete {
                    let chained = !awaitingKeyframe
                        && horizon.map { $0 &+ 1 == head.frameId } == true
                    pending.removeFirst()
                    if head.keyframe || chained {
                        deliver(head)
                    } else {
                        retire(head.frameId, keyframe: false, fate: .discarded)
                        loseReference()
                    }
                    continue
                }
                let newer = pending.dropFirst()
                let superseded = head.keyframe
                    ? newer.contains { $0.keyframe && $0.complete }
                    : newer.contains { $0.complete }
                guard superseded || pending.count > ScreenWire.maxPendingFrames else { break }
                pending.removeFirst()
                retire(head.frameId, keyframe: head.keyframe, fate: .lost)
                loseReference()
            }
        }

        private func deliver(_ done: Partial) {
            retire(done.frameId, keyframe: done.keyframe, fate: .delivered)
            framesComplete += 1
            if done.keyframe {
                awaitingKeyframe = false
                keyframeRequestPending = false
                lastCompletedKeyframeId = done.frameId
                keyframeAckPending = done.frameId
            }
            var data = Data(capacity: done.slots.reduce(0) { $0 + ($1?.count ?? 0) })
            for slot in done.slots {
                data.append(slot ?? Data())
            }
            ready.append(AssembledFrame(
                frameId: done.frameId,
                ptsMicros: done.ptsMicros,
                keyframe: done.keyframe,
                data: data
            ))
        }

        /// Advance the horizon to `frameId`. Ids skipped on the way count as
        /// lost only when they cut a decodable stream: not while already
        /// waiting for a keyframe, and not when a keyframe follows them (the
        /// host skips deltas it knows are undecodable).
        private func retire(_ frameId: UInt64, keyframe: Bool, fate: Fate) {
            if !awaitingKeyframe, !keyframe, let horizon, frameId > horizon {
                framesDropped &+= frameId - horizon - 1
            }
            switch fate {
            case .delivered: break
            case .lost: framesDropped &+= 1
            case .discarded: framesDiscarded &+= 1
            }
            horizon = max(horizon ?? frameId, frameId)
        }

        private func loseReference() {
            if !awaitingKeyframe {
                awaitingKeyframe = true
                keyframeRequestPending = true
            }
        }
    }

    // MARK: - Feedback (viewer → host, ~1 Hz)

    struct ViewerPressure: Equatable, Sendable {
        var decodeDropped: UInt32 = 0
        var renderDropped: UInt32 = 0
        var queueDropped: UInt32 = 0
        var decodeLatencyMicros: UInt32 = 0
    }

    struct Feedback {
        static let extensionVersion: UInt8 = 1

        var intervalMillis: UInt32
        var framesComplete: UInt32
        var framesDropped: UInt32
        var staleFragments: UInt32
        var keyframesSeen: UInt32
        var reportId: UInt64 = 0
        var inflightFrames: UInt32 = 0
        var decodeDropped: UInt32 = 0
        var renderDropped: UInt32 = 0
        var queueDropped: UInt32 = 0
        var decodeLatencyMicros: UInt32 = 0
        var rttMicros: UInt32? = nil

        func encode() -> Data {
            var out = Data(capacity: 54)
            out.append(ScreenWire.tagFeedback)
            out.appendBigEndian(intervalMillis)
            out.appendBigEndian(framesComplete)
            out.appendBigEndian(framesDropped)
            out.appendBigEndian(staleFragments)
            out.appendBigEndian(keyframesSeen)
            out.append(Self.extensionVersion)
            out.appendBigEndian(reportId)
            out.appendBigEndian(inflightFrames)
            out.appendBigEndian(decodeDropped)
            out.appendBigEndian(renderDropped)
            out.appendBigEndian(queueDropped)
            out.appendBigEndian(decodeLatencyMicros)
            out.appendBigEndian(rttMicros ?? 0)
            return out
        }

        static func decode(_ data: Data) -> Feedback? {
            var reader = WireReader(data)
            guard reader.u8() == ScreenWire.tagFeedback,
                  let interval = reader.u32(),
                  let complete = reader.u32(),
                  let dropped = reader.u32(),
                  let stale = reader.u32(),
                  let keyframes = reader.u32()
            else { return nil }
            var feedback = Feedback(
                intervalMillis: interval,
                framesComplete: complete,
                framesDropped: dropped,
                staleFragments: stale,
                keyframesSeen: keyframes
            )
            guard !reader.isEmpty else { return feedback }
            guard let version = reader.u8() else { return nil }
            guard version == Self.extensionVersion else { return feedback }
            guard let reportId = reader.u64(),
                  let inflight = reader.u32(),
                  let decodeDropped = reader.u32(),
                  let renderDropped = reader.u32(),
                  let queueDropped = reader.u32(),
                  let decodeLatency = reader.u32(),
                  let rtt = reader.u32()
            else { return nil }
            feedback.reportId = reportId
            feedback.inflightFrames = inflight
            feedback.decodeDropped = decodeDropped
            feedback.renderDropped = renderDropped
            feedback.queueDropped = queueDropped
            feedback.decodeLatencyMicros = decodeLatency
            feedback.rttMicros = rtt == 0 ? nil : rtt
            return feedback
        }
    }

    enum Probe: Equatable {
        case ping(UInt64)
        case pong(UInt64)
        case configAck
        case inputAck(UInt64)
        case keyframeAck(UInt64)

        func encode() -> Data {
            var out = Data(capacity: 9)
            switch self {
            case let .ping(nonce):
                out.append(ScreenWire.tagPing)
                out.appendBigEndian(nonce)
            case let .pong(nonce):
                out.append(ScreenWire.tagPong)
                out.appendBigEndian(nonce)
            case .configAck:
                out.append(ScreenWire.tagConfigAck)
            case let .inputAck(sequence):
                out.append(ScreenWire.tagInputAck)
                out.appendBigEndian(sequence)
            case let .keyframeAck(frameId):
                out.append(ScreenWire.tagKeyframeAck)
                out.appendBigEndian(frameId)
            }
            return out
        }

        static func decode(_ data: Data) -> Probe? {
            var reader = WireReader(data)
            guard let tag = reader.u8() else { return nil }
            if tag == ScreenWire.tagConfigAck {
                return reader.isEmpty ? .configAck : nil
            }
            guard let nonce = reader.u64(), reader.isEmpty else { return nil }
            switch tag {
            case ScreenWire.tagPing: return .ping(nonce)
            case ScreenWire.tagPong: return .pong(nonce)
            case ScreenWire.tagInputAck: return .inputAck(nonce)
            case ScreenWire.tagKeyframeAck: return .keyframeAck(nonce)
            default: return nil
            }
        }
    }

    // MARK: - Input (viewer → host)

    enum PointerButton: UInt8 {
        case left = 1
        case right = 2
        case middle = 3
    }

    /// Modifier bits, mirroring the macOS event flags the host sets.
    struct Modifiers: OptionSet {
        let rawValue: UInt16
        static let shift = Modifiers(rawValue: 1 << 0)
        static let control = Modifiers(rawValue: 1 << 1)
        static let option = Modifiers(rawValue: 1 << 2)
        static let command = Modifiers(rawValue: 1 << 3)
        static let capsLock = Modifiers(rawValue: 1 << 4)
        static let function = Modifiers(rawValue: 1 << 5)
    }

    /// Coordinates are normalized `0...1` against the shared frame, origin
    /// top-left. `keycode` is a macOS virtual keycode (kVK_*). Scroll deltas
    /// are in lines; positive dy scrolls content up.
    enum InputEvent {
        case pointerMove(x: Float, y: Float)
        case pointerButton(button: PointerButton, pressed: Bool, x: Float, y: Float)
        case scroll(dx: Float, dy: Float, x: Float, y: Float)
        case key(keycode: UInt16, pressed: Bool, modifiers: Modifiers)

        var encodedLength: Int {
            switch self {
            case .pointerMove: 9
            case .pointerButton: 11
            case .scroll: 17
            case .key: 6
            }
        }

        fileprivate func encode(into out: inout Data) {
            switch self {
            case let .pointerMove(x, y):
                out.append(1)
                out.appendBigEndian(x.bitPattern)
                out.appendBigEndian(y.bitPattern)
            case let .pointerButton(button, pressed, x, y):
                out.append(2)
                out.append(button.rawValue)
                out.append(pressed ? 1 : 0)
                out.appendBigEndian(x.bitPattern)
                out.appendBigEndian(y.bitPattern)
            case let .scroll(dx, dy, x, y):
                out.append(3)
                out.appendBigEndian(dx.bitPattern)
                out.appendBigEndian(dy.bitPattern)
                out.appendBigEndian(x.bitPattern)
                out.appendBigEndian(y.bitPattern)
            case let .key(keycode, pressed, modifiers):
                out.append(4)
                out.appendBigEndian(keycode)
                out.append(pressed ? 1 : 0)
                out.appendBigEndian(modifiers.rawValue)
            }
        }

        fileprivate static func decode(from reader: inout WireReader) -> InputEvent? {
            switch reader.u8() {
            case 1:
                guard let x = reader.f32(), let y = reader.f32() else { return nil }
                return .pointerMove(x: x, y: y)
            case 2:
                guard let rawButton = reader.u8(),
                      let button = PointerButton(rawValue: rawButton),
                      let pressed = reader.u8(),
                      let x = reader.f32(), let y = reader.f32()
                else { return nil }
                return .pointerButton(button: button, pressed: pressed != 0, x: x, y: y)
            case 3:
                guard let dx = reader.f32(), let dy = reader.f32(),
                      let x = reader.f32(), let y = reader.f32()
                else { return nil }
                return .scroll(dx: dx, dy: dy, x: x, y: y)
            case 4:
                guard let keycode = reader.u16(),
                      let pressed = reader.u8(),
                      let rawModifiers = reader.u16()
                else { return nil }
                return .key(
                    keycode: keycode,
                    pressed: pressed != 0,
                    modifiers: Modifiers(rawValue: rawModifiers)
                )
            default:
                return nil
            }
        }
    }

    /// A coalesced burst of input. `sequence` numbers batches monotonically;
    /// the host drops batches at or below the last applied sequence so
    /// duplicated or reordered datagrams cannot replay input.
    struct InputBatch {
        var sequence: UInt64
        var events: [InputEvent]

        var containsRelease: Bool {
            events.contains { event in
                switch event {
                case let .pointerButton(_, pressed, _, _),
                     let .key(_, pressed, _):
                    return !pressed
                case .pointerMove, .scroll:
                    return false
                }
            }
        }

        func encode() -> Data {
            var out = Data(capacity: 10 + events.count * 17)
            out.append(ScreenWire.tagInputBatch)
            out.appendBigEndian(sequence)
            let count = min(events.count, Int(UInt8.max))
            out.append(UInt8(count))
            for event in events.prefix(count) {
                event.encode(into: &out)
            }
            return out
        }

        static func decode(_ data: Data) -> InputBatch? {
            var reader = WireReader(data)
            guard reader.u8() == ScreenWire.tagInputBatch,
                  let sequence = reader.u64(),
                  let count = reader.u8()
            else { return nil }
            var events: [InputEvent] = []
            events.reserveCapacity(Int(count))
            for _ in 0..<count {
                guard let event = InputEvent.decode(from: &reader) else { return nil }
                events.append(event)
            }
            guard reader.isEmpty else { return nil }
            return InputBatch(sequence: sequence, events: events)
        }
    }

    // MARK: - Control messages (reliable stream)

    /// Decoder bootstrap: codec, dimensions, and out-of-band parameter sets
    /// (SPS/PPS for H.264, VPS/SPS/PPS for HEVC), each without start codes.
    struct Config {
        var codec: Codec
        var width: UInt32
        var height: UInt32
        var fps: UInt16
        var parameterSets: [Data]
    }

    enum ControlMessage {
        case config(Config)
        case goodbye
        case error(String)
        /// Viewer asks the host to force an IDR — sent on attach and after a
        /// stretch of undecodable frames.
        case keyframeRequest
        /// Viewer → host over the relay, which has no COMETSCR handshake: the
        /// session token from the SDP.
        case hello(token: String)

        func encode() -> Data {
            switch self {
            case let .config(config):
                var out = Data(capacity: 16)
                out.append(1)
                out.append(config.codec.rawValue)
                out.appendBigEndian(config.width)
                out.appendBigEndian(config.height)
                out.appendBigEndian(config.fps)
                let count = min(config.parameterSets.count, Int(UInt8.max))
                out.append(UInt8(count))
                for set in config.parameterSets.prefix(count) {
                    let length = UInt16(min(set.count, Int(UInt16.max)))
                    out.appendBigEndian(length)
                    out.append(set.prefix(Int(length)))
                }
                return out
            case .goodbye:
                return Data([2])
            case let .error(text):
                var out = Data(capacity: 1 + text.utf8.count)
                out.append(3)
                out.append(contentsOf: Array(text.utf8))
                return out
            case .keyframeRequest:
                return Data([4])
            case let .hello(token):
                var out = Data(capacity: 1 + token.utf8.count)
                out.append(5)
                out.append(contentsOf: Array(token.utf8))
                return out
            }
        }

        static func decode(_ data: Data) -> ControlMessage? {
            var reader = WireReader(data)
            switch reader.u8() {
            case 1:
                guard let rawCodec = reader.u8(),
                      let codec = Codec(rawValue: rawCodec),
                      let width = reader.u32(),
                      let height = reader.u32(),
                      let fps = reader.u16(),
                      let count = reader.u8()
                else { return nil }
                var parameterSets: [Data] = []
                parameterSets.reserveCapacity(Int(count))
                for _ in 0..<count {
                    guard let length = reader.u16(),
                          let set = reader.take(Int(length))
                    else { return nil }
                    parameterSets.append(set)
                }
                guard reader.isEmpty else { return nil }
                return .config(Config(
                    codec: codec,
                    width: width,
                    height: height,
                    fps: fps,
                    parameterSets: parameterSets
                ))
            case 2:
                return .goodbye
            case 3:
                return .error(String(decoding: reader.rest(), as: UTF8.self))
            case 4:
                return .keyframeRequest
            case 5:
                guard let token = String(data: reader.rest(), encoding: .utf8) else { return nil }
                return .hello(token: token)
            default:
                return nil
            }
        }
    }

    // MARK: - Relay framing (WebSocket, either direction)

    static let relayControl: UInt8 = 0x01
    static let relayDatagram: UInt8 = 0x02
    static let relayVideo: UInt8 = 0x03
    /// Stamped by the edge's relay room (viewer count, to the host only).
    static let relayPresence: UInt8 = 0x10
    /// Tag + frameId + pts + flags + codec + width + height.
    static let relayVideoHeaderLength = 1 + 8 + 8 + 1 + 1 + 4 + 4

    /// A whole access unit: a WebSocket message needs no fragmenting.
    struct RelayVideoFrame {
        var frameId: UInt64
        var ptsMicros: UInt64
        var keyframe: Bool
        var codec: Codec
        var width: UInt32
        var height: UInt32
        var data: Data
    }

    /// One binary relay message. Datagram bodies stay raw so the existing
    /// datagram decoders (probes, cursor, feedback, input) read them.
    enum RelayFrame {
        case control(ControlMessage)
        case datagram(Data)
        case video(RelayVideoFrame)
        case presence(viewers: UInt32)

        func encode() -> Data {
            switch self {
            case let .control(message):
                return Data([ScreenWire.relayControl]) + message.encode()
            case let .datagram(datagram):
                return Data([ScreenWire.relayDatagram]) + datagram
            case let .video(frame):
                var out = Data(capacity: ScreenWire.relayVideoHeaderLength + frame.data.count)
                out.append(ScreenWire.relayVideo)
                out.appendBigEndian(frame.frameId)
                out.appendBigEndian(frame.ptsMicros)
                out.append(frame.keyframe ? 1 : 0)
                out.append(frame.codec.rawValue)
                out.appendBigEndian(frame.width)
                out.appendBigEndian(frame.height)
                out.append(frame.data)
                return out
            case let .presence(viewers):
                var out = Data([ScreenWire.relayPresence])
                out.appendBigEndian(viewers)
                return out
            }
        }

        static func decode(_ data: Data) -> RelayFrame? {
            var reader = WireReader(data)
            switch reader.u8() {
            case ScreenWire.relayControl:
                return ControlMessage.decode(reader.rest()).map(RelayFrame.control)
            case ScreenWire.relayDatagram:
                let body = reader.rest()
                return body.isEmpty ? nil : .datagram(body)
            case ScreenWire.relayVideo:
                guard data.count <= ScreenWire.relayVideoHeaderLength + ScreenWire.maxFrameLength,
                      let frameId = reader.u64(),
                      let pts = reader.u64(),
                      let flags = reader.u8(),
                      let rawCodec = reader.u8(),
                      let codec = Codec(rawValue: rawCodec),
                      let width = reader.u32(),
                      let height = reader.u32()
                else { return nil }
                return .video(RelayVideoFrame(
                    frameId: frameId,
                    ptsMicros: pts,
                    keyframe: flags & 1 != 0,
                    codec: codec,
                    width: width,
                    height: height,
                    data: reader.rest()
                ))
            case ScreenWire.relayPresence:
                guard let viewers = reader.u32(), reader.isEmpty else { return nil }
                return .presence(viewers: viewers)
            default:
                return nil
            }
        }
    }
}

// MARK: - Byte cursor

/// Big-endian byte cursor over a `Data`, index-base safe for slices.
struct WireReader {
    private let data: Data
    private var at: Data.Index

    init(_ data: Data) {
        self.data = data
        self.at = data.startIndex
    }

    var isEmpty: Bool { at == data.endIndex }

    mutating func take(_ n: Int) -> Data? {
        guard let end = data.index(at, offsetBy: n, limitedBy: data.endIndex) else { return nil }
        let slice = data.subdata(in: at..<end)
        at = end
        return slice
    }

    mutating func u8() -> UInt8? {
        take(1)?.first
    }

    mutating func u16() -> UInt16? {
        guard let bytes = take(2) else { return nil }
        return bytes.reduce(UInt16(0)) { ($0 << 8) | UInt16($1) }
    }

    mutating func u32() -> UInt32? {
        guard let bytes = take(4) else { return nil }
        return bytes.reduce(UInt32(0)) { ($0 << 8) | UInt32($1) }
    }

    mutating func u64() -> UInt64? {
        guard let bytes = take(8) else { return nil }
        return bytes.reduce(UInt64(0)) { ($0 << 8) | UInt64($1) }
    }

    mutating func f32() -> Float? {
        guard let bits = u32() else { return nil }
        return Float(bitPattern: bits)
    }

    mutating func rest() -> Data {
        let slice = data.subdata(in: at..<data.endIndex)
        at = data.endIndex
        return slice
    }
}

private extension Data {
    mutating func appendBigEndian<T: FixedWidthInteger>(_ value: T) {
        Swift.withUnsafeBytes(of: value.bigEndian) { append(contentsOf: $0) }
    }
}
