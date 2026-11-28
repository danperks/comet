// Screen-share signaling + P2P client.
// DeviceRoom carries SDP only; video rides a direct QUIC connection —
// fragments on unreliable datagrams, control on one reliable stream, TLS
// pinned to the certificate hash from the SDP. When no direct path answers
// (a NAT in the way), media goes through the edge's authenticated WebSocket
// relay room the SDP names. Hosts that don't offer QUIC get the legacy
// length-prefixed COMETSCR TCP protocol, also over NetworkConnection (no
// CFStream, no poll loops). The `comet-*` SDP lines,
// ALPN and COMETSCR magic are the engine's wire contract, not branding.

import CryptoKit
import Foundation
import Network
import Security

enum ScreenRole: String, Decodable {
    case preview, share
}

enum ScreenPermission: String, Decodable {
    case granted, denied, unsupported
}

struct ScreenCapability: Decodable, Equatable {
    var supported: Bool
    var permission: ScreenPermission
    var canShare: Bool
    var displayCount: UInt32?

    /// Omit every Screen control. TCC-denied stays visible so we can ask to Allow.
    var hideScreenUI: Bool {
        if permission == .denied { return false }
        if canShare { return false }
        return true
    }
}

struct ScreenDisplay: Decodable, Identifiable, Equatable {
    var id: UInt32
    var width: UInt32
    var height: UInt32
    var isDefault: Bool
    /// A display the host made for a share, not one of its monitors.
    var isVirtual: Bool?
}

struct ListDisplaysResult: Decodable {
    var displays: [ScreenDisplay]
    var capability: ScreenCapability
    /// The host can make a display for a share. Absent on hosts that can't
    /// (other platforms) or predate it; they mirror.
    var virtualDisplays: Bool?
    /// The host can also have its monitor mirror that display
    /// (`ScreenDisplayChoice.mirrorFitted`). Absent on hosts that can't
    /// (headless, or from before it).
    var fittedMirror: Bool?
}

/// The display a host made for a share: points, and pixels per point.
struct ScreenVirtualDisplay: Decodable, Equatable {
    var width: UInt32
    var height: UInt32
    var scale: UInt32
}

struct SessionDescription: Codable, Equatable {
    var type: String
    var sdp: String
}

struct IceCandidate: Codable, Equatable {
    var candidate: String
    var sdpMid: String?
    var sdpMLineIndex: UInt16?
}

struct ScreenStart: Decodable {
    var sessionId: String
    var role: ScreenRole
    var offer: SessionDescription
    /// Set when the share is on a display made for it; nil when it mirrors.
    var virtualDisplay: ScreenVirtualDisplay?
    /// A host monitor mirrors that display. Absent otherwise.
    var fittedMirror: Bool?
}

/// `CaptureScreenFrame` reply: one standalone keyframe with the parameter
/// sets it needs. There is no session behind it; the host capture has stopped.
struct ScreenSnapshot: Decodable {
    var codec: String
    var width: UInt32
    var height: UInt32
    /// Base64 Annex-B access unit.
    var data: String
    /// Base64 SPS/PPS (H.264) or VPS/SPS/PPS (HEVC).
    var parameterSets: [String]
}

struct OkReply: Decodable {
    var ok: Bool?
}

/// QUIC listener advertised alongside the TCP fallback, with the SHA-256 of
/// the host's self-signed certificate for pinning.
struct QuicOffer: Equatable {
    var port: UInt16
    var certSHA256: Data
    /// The QUIC socket's own public mapping (`a=comet-quic-srflx:`): behind a
    /// NAT the public port differs from `port`.
    var srflxIP: String?
    var srflxPort: UInt16?
}

struct ScreenEndpoint {
    var sessionId: String
    var token: String
    var port: UInt16
    var candidates: [SocketCandidate]
    var quic: QuicOffer?
    /// The edge relay room (`a=comet-relay:`), for when no direct path works.
    var relayURL: URL?
}

struct SocketCandidate {
    var ip: String
    var port: UInt16
    var isSrflx: Bool
}

enum ScreenSDP {
    static func parse(_ sdp: String) -> ScreenEndpoint? {
        var sessionId: String?
        var token: String?
        var port: UInt16 = 0
        var quicPort: UInt16?
        var certHex: String?
        var srflx: (ip: String, port: UInt16)?
        var relayURL: URL?
        var candidates: [SocketCandidate] = []
        for raw in sdp.split(whereSeparator: \.isNewline) {
            let line = raw.trimmingCharacters(in: .whitespaces)
            if line.hasPrefix("a=ice-ufrag:") {
                sessionId = String(line.dropFirst("a=ice-ufrag:".count))
            } else if line.hasPrefix("a=ice-pwd:") {
                token = String(line.dropFirst("a=ice-pwd:".count))
            } else if line.hasPrefix("m=application ") {
                let rest = line.dropFirst("m=application ".count)
                if let first = rest.split(separator: " ").first, let parsed = UInt16(first) {
                    port = parsed
                }
            } else if line.hasPrefix("a=comet-quic-srflx:") {
                let value = line.dropFirst("a=comet-quic-srflx:".count)
                if let colon = value.lastIndex(of: ":"),
                   IPv4Address(String(value[..<colon])) != nil,
                   let mapped = UInt16(value[value.index(after: colon)...]), mapped > 0 {
                    srflx = (String(value[..<colon]), mapped)
                }
            } else if line.hasPrefix("a=comet-relay:") {
                let value = String(line.dropFirst("a=comet-relay:".count))
                if let url = URL(string: value), ["ws", "wss"].contains(url.scheme?.lowercased()) {
                    relayURL = url
                }
            } else if line.hasPrefix("a=comet-quic:") {
                quicPort = UInt16(line.dropFirst("a=comet-quic:".count))
            } else if line.hasPrefix("a=comet-cert-sha256:") {
                certHex = String(line.dropFirst("a=comet-cert-sha256:".count))
            } else if line.hasPrefix("a=candidate:") {
                if let cand = parseCandidate(String(line.dropFirst("a=candidate:".count))) {
                    candidates.append(cand)
                }
            }
        }
        guard let sessionId, let token, !candidates.isEmpty else { return nil }
        if port == 0 { port = candidates[0].port }
        var quic: QuicOffer?
        if let quicPort, quicPort > 0,
           let certHex, let pin = Data(hexEncoded: certHex), pin.count == 32 {
            quic = QuicOffer(
                port: quicPort, certSHA256: pin, srflxIP: srflx?.ip, srflxPort: srflx?.port
            )
        }
        return ScreenEndpoint(
            sessionId: sessionId,
            token: token,
            port: port,
            candidates: candidates,
            quic: quic,
            relayURL: relayURL
        )
    }

    private static func parseCandidate(_ rest: String) -> SocketCandidate? {
        let parts = rest.split(separator: " ").map(String.init)
        // {foundation} 1 TCP {priority} {ip} {port} typ {kind}
        guard parts.count >= 8, let port = UInt16(parts[5]) else { return nil }
        return SocketCandidate(ip: parts[4], port: port, isSrflx: parts[7] == "srflx")
    }
}

/// Mirror of the engine's `media::tcp_fallback_allowed`: the plaintext TCP
/// fallback only dials loopback, RFC 1918, CGNAT/Tailscale (100.64/10), IPv6
/// ULA (fc00::/7) and link-local (fe80::/10). The host refuses anything else.
enum ScreenTCPFallback {
    static func allowed(_ ip: String) -> Bool {
        if let v4 = IPv4Address(ip), !ip.contains(":") {
            return privateIPv4([UInt8](v4.rawValue))
        }
        guard !ip.contains("%"), let v6 = IPv6Address(ip) else { return false }
        let bytes = [UInt8](v6.rawValue)
        if bytes[0..<10].allSatisfy({ $0 == 0 }), bytes[10] == 0xff, bytes[11] == 0xff {
            return privateIPv4(Array(bytes[12...]))
        }
        if bytes[0..<15].allSatisfy({ $0 == 0 }), bytes[15] == 1 { return true }
        return bytes[0] & 0xfe == 0xfc || (bytes[0] == 0xfe && bytes[1] & 0xc0 == 0x80)
    }

    private static func privateIPv4(_ octets: [UInt8]) -> Bool {
        guard octets.count == 4 else { return false }
        let (a, b) = (octets[0], octets[1])
        return a == 127 || a == 10 || (a == 172 && (16...31).contains(b))
            || (a == 192 && b == 168) || (a == 100 && (64...127).contains(b))
    }
}

/// How a failed share reads in the viewer. The host's opt-in refusal
/// (`zeron_proto::screen::SHARING_OFF_ERROR`) is shown as-is, under its own
/// heading, since only the person at that machine can fix it.
enum ScreenShareFailure: Equatable {
    case sharingOff(String)
    case unsupported
    case other(String)

    /// `zeron_proto::screen::SHARING_OFF_MARKER`.
    static let sharingOffMarker = "screen sharing is off"

    init(message: String) {
        if message.contains(Self.sharingOffMarker) {
            self = .sharingOff(message)
        } else if message.hasPrefix("unknown method: ") {
            self = .unsupported
        } else {
            self = .other(message)
        }
    }

    var title: String? {
        switch self {
        case .sharingOff: "Screen sharing is off"
        case .unsupported: "Screen sharing unavailable"
        case .other: nil
        }
    }

    var detail: String {
        switch self {
        case let .sharingOff(message): message
        case .unsupported: "This device's Zeron doesn't support screen sharing yet."
        case let .other(message): message
        }
    }
}

struct VideoConfiguration {
    var width: UInt32
    var height: UInt32
    var fps: UInt16
    var parameterSets: [Data]
    var codec: ScreenWire.Codec = .h264
}

struct VideoFrame {
    var frameId: UInt64
    var ptsMicros: UInt64
    var keyframe: Bool
    var data: Data
}

enum ScreenMediaMessage {
    case config(VideoConfiguration)
    case frame(VideoFrame)
    case cursorPosition(x: UInt32, y: UInt32, visible: Bool)
    case goodbye
    case error(String)
}

/// One-consumer mailbox with lossless ordered controls and a latest-frame
/// slot. Video pressure can never evict config/goodbye/error. The deltas
/// right behind a pending keyframe queue up instead (the reassembler hands
/// them out together): replacing the keyframe would strand all of them.
final class ScreenMediaMailbox: @unchecked Sendable {
    /// About a quarter second at 60 fps; past it the reader is behind anyway.
    static let maxChainedFrames = 16

    private let lock = NSLock()
    private var controls: [ScreenMediaMessage] = []
    private var frames: [ScreenMediaMessage] = []
    private var cursor: ScreenMediaMessage?
    private var waiter: CheckedContinuation<ScreenMediaMessage, Error>?
    private var finished = false
    private var finishError: Error?
    private var configured = false
    private var readerCancelled = false

    /// Returns true when an older pending frame was replaced.
    @discardableResult
    func yield(_ message: ScreenMediaMessage) -> Bool {
        var continuation: CheckedContinuation<ScreenMediaMessage, Error>?
        var droppedFrame = false
        lock.withLock {
            guard !finished else { return }
            switch message {
            case let .frame(incoming):
                if configured, let waiter {
                    self.waiter = nil
                    continuation = waiter
                } else if !incoming.keyframe,
                          case let .frame(head)? = frames.first, head.keyframe,
                          frames.count < Self.maxChainedFrames {
                    frames.append(message)
                } else {
                    droppedFrame = !frames.isEmpty
                    frames = [message]
                }
            case .config:
                configured = true
                if let waiter {
                    self.waiter = nil
                    continuation = waiter
                } else {
                    controls.append(message)
                }
            case .cursorPosition:
                cursor = message
                guard configured, let waiter else { return }
                self.waiter = nil
                self.cursor = nil
                continuation = waiter
            case .goodbye, .error:
                if let waiter {
                    self.waiter = nil
                    continuation = waiter
                } else {
                    controls.append(message)
                }
            }
        }
        continuation?.resume(returning: message)
        return droppedFrame
    }

    func beginConfiguration() {
        lock.withLock {
            configured = false
            frames.removeAll()
            cursor = nil
        }
    }

    func next() async throws -> ScreenMediaMessage {
        try Task.checkCancellation()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                var immediate: Result<ScreenMediaMessage, Error>?
                lock.withLock {
                    if readerCancelled {
                        immediate = .failure(CancellationError())
                    } else if !controls.isEmpty {
                        immediate = .success(controls.removeFirst())
                    } else if configured, !frames.isEmpty {
                        immediate = .success(frames.removeFirst())
                    } else if configured, let cursor {
                        self.cursor = nil
                        immediate = .success(cursor)
                    } else if finished {
                        immediate = .failure(finishError ?? ScreenP2PError.closed)
                    } else {
                        precondition(waiter == nil, "screen mailbox has multiple readers")
                        waiter = continuation
                    }
                }
                if let immediate {
                    continuation.resume(with: immediate)
                }
            }
        } onCancel: {
            self.cancelReader()
        }
    }

    private func cancelReader() {
        var continuation: CheckedContinuation<ScreenMediaMessage, Error>?
        lock.withLock {
            readerCancelled = true
            continuation = waiter
            waiter = nil
        }
        continuation?.resume(throwing: CancellationError())
    }

    func finish(throwing error: Error? = nil) {
        var continuation: CheckedContinuation<ScreenMediaMessage, Error>?
        lock.withLock {
            guard !finished else { return }
            finished = true
            finishError = error
            if controls.isEmpty, let waiter {
                continuation = waiter
                self.waiter = nil
                frames.removeAll()
                cursor = nil
            }
        }
        continuation?.resume(throwing: error ?? ScreenP2PError.closed)
    }
}

enum ScreenP2PError: LocalizedError {
    case invalidOffer
    case directConnectFailed
    case handshake
    case unauthorized
    case closed
    case noPrivateRoute

    var errorDescription: String? {
        switch self {
        case .invalidOffer: "invalid screen offer"
        case .directConnectFailed: "direct connect failed"
        case .noPrivateRoute:
            "no private-network route to this screen (the unencrypted fallback stays on LAN/VPN)"
        case .handshake: "screen handshake failed"
        case .unauthorized: "unauthorized"
        case .closed: "screen connection closed"
        }
    }
}

/// The viewer's side of the screen transport. Prefers the host's QUIC offer
/// (frames as datagrams, control on a reliable stream); when that doesn't
/// answer, the edge relay room the offer names, then the legacy TCP protocol
/// (private networks only).
actor ScreenP2PClient {
    private var session: (any ScreenSession)?
    private let pressureProvider: @Sendable () -> ScreenWire.ViewerPressure
    private let bearerProvider: @Sendable () async -> String?

    /// How long direct QUIC gets before an offer with a relay room goes there.
    static let relayFallbackAfter: Duration = .seconds(2)

    /// `bearerProvider` authenticates the relay's WebSocket as this account;
    /// nil (or no bearer) keeps the share direct-only.
    init(
        bearerProvider: @escaping @Sendable () async -> String? = { nil },
        pressureProvider: @escaping @Sendable () -> ScreenWire.ViewerPressure = {
            ScreenWire.ViewerPressure()
        }
    ) {
        self.bearerProvider = bearerProvider
        self.pressureProvider = pressureProvider
    }

    func connect(sdp: String) async throws {
        guard let endpoint = ScreenSDP.parse(sdp) else { throw ScreenP2PError.invalidOffer }
        let ordered = endpoint.candidates.sorted { !$0.isSrflx && $1.isSrflx }
        let token = endpoint.token
        let pressureProvider = self.pressureProvider
        if let quic = endpoint.quic {
            let targets = Self.quicTargets(ordered, quic)
            do {
                let budget = endpoint.relayURL == nil
                    ? ScreenTransport.connectTimeout + .milliseconds(250 * targets.count)
                    : Self.relayFallbackAfter
                adopt(try await withConnectTimeout(budget) {
                    try await Self.raceCandidates(targets) { candidate in
                        try await QuicScreenSession.connect(
                            host: candidate.ip,
                            port: candidate.port,
                            pinnedCertSHA256: quic.certSHA256,
                            token: token,
                            pressureProvider: pressureProvider
                        )
                    }
                })
                return
            } catch {
                // Host offered QUIC but nothing answered; the relay or the
                // TCP listener may still be reachable.
            }
        }
        var relayFailure: Error?
        if let room = endpoint.relayURL, let bearer = await bearerProvider() {
            do {
                adopt(try await RelayScreenSession.connect(
                    room: room, bearer: bearer, token: token, pressureProvider: pressureProvider
                ))
                return
            } catch {
                relayFailure = error
            }
        }
        let plaintext = ordered.filter { ScreenTCPFallback.allowed($0.ip) }
        guard !plaintext.isEmpty else { throw relayFailure ?? ScreenP2PError.noPrivateRoute }
        adopt(try await Self.raceCandidates(plaintext) { candidate in
            try await TcpScreenSession.connect(
                host: candidate.ip, port: candidate.port, token: token
            )
        })
    }

    /// Where the QUIC listener can be reached: every candidate at the offered
    /// port, except the host's public address, which goes to the port its
    /// QUIC socket's own STUN probe saw (what the NAT really mapped); that
    /// mapping is dialed even when no candidate named it. Mirrors the engine's
    /// `quic_targets`.
    static func quicTargets(_ ordered: [SocketCandidate], _ quic: QuicOffer) -> [SocketCandidate] {
        var targets = ordered.map { candidate in
            var target = candidate
            if let ip = quic.srflxIP, let port = quic.srflxPort, candidate.ip == ip {
                target.port = port
            } else {
                target.port = quic.port
            }
            return target
        }
        if let ip = quic.srflxIP, let port = quic.srflxPort {
            targets.append(SocketCandidate(ip: ip, port: port, isSrflx: true))
        }
        var seen = Set<String>()
        return targets.filter { seen.insert("\($0.ip) \($0.port)").inserted }
    }

    /// Dials every candidate concurrently, staggered by preference
    /// (happy-eyeballs style): the LAN address usually answers within one
    /// stagger, while an unroutable one no longer costs its full timeout.
    /// First success wins and cancels the rest.
    private static func raceCandidates(
        _ candidates: [SocketCandidate],
        connect: @escaping @Sendable (SocketCandidate) async throws -> any ScreenSession
    ) async throws -> any ScreenSession {
        guard !candidates.isEmpty else { throw ScreenP2PError.directConnectFailed }
        return try await withThrowingTaskGroup(of: (any ScreenSession).self) { group in
            for (rank, candidate) in candidates.enumerated() {
                group.addTask {
                    if rank > 0 {
                        try await Task.sleep(for: .milliseconds(250 * rank))
                    }
                    return try await connect(candidate)
                }
            }
            var last: Error = ScreenP2PError.directConnectFailed
            while !group.isEmpty {
                do {
                    guard let session = try await group.next() else { break }
                    group.cancelAll()
                    return session
                } catch is CancellationError {
                    // A staggered attempt cancelled by the winner; keep the
                    // real failure for the error message.
                } catch {
                    last = error
                }
            }
            throw last
        }
    }

    func readMessage() async throws -> ScreenMediaMessage {
        guard let session else { throw ScreenP2PError.closed }
        return try await session.readMessage()
    }

    /// Whether the connected transport can carry remote-control input.
    var supportsInput: Bool { session?.supportsInput ?? false }

    /// Fire-and-forget: input rides unreliable datagrams, so a failed send is
    /// treated like a lost datagram rather than a session error.
    func sendInput(_ batch: ScreenWire.InputBatch) async {
        guard let session, session.supportsInput else { return }
        try? await session.sendInput(batch)
    }

    func requestKeyframe() async {
        try? await session?.requestKeyframe()
    }

    func close() {
        session?.stop()
        session = nil
    }

    private func adopt(_ session: any ScreenSession) {
        self.session?.stop()
        self.session = session
    }
}

// MARK: - Transport shared bits

private protocol ScreenSession: Sendable {
    /// Whether the transport carries viewer→host input (QUIC and the relay;
    /// the legacy TCP protocol has no input path).
    var supportsInput: Bool { get }
    func readMessage() async throws -> ScreenMediaMessage
    func sendInput(_ batch: ScreenWire.InputBatch) async throws
    func requestKeyframe() async throws
    func stop()
}

private enum ScreenTransport {
    /// Must match `crates/engine/src/screen/quic.rs`.
    static let alpn = "comet-screen"
    static let maxControlLength = 1024 * 1024
    /// Must match `crates/engine/src/screen/media.rs` MAX_PAYLOAD.
    static let maxTcpPayload = 8 * 1024 * 1024
    static let connectTimeout: Duration = .seconds(3)

    /// COMETSCR magic + u32 token length + token; the first bytes on either
    /// transport.
    static func handshake(token: String) -> Data {
        var packet = Data("COMETSCR".utf8)
        let tokenData = Data(token.utf8)
        packet.appendBigEndian(UInt32(tokenData.count))
        packet.append(tokenData)
        return packet
    }

    /// u32 length prefix + control message body, the reliable-stream framing.
    static func control(_ message: ScreenWire.ControlMessage) -> Data {
        let body = message.encode()
        var packet = Data(capacity: 4 + body.count)
        packet.appendBigEndian(UInt32(body.count))
        packet.append(body)
        return packet
    }

    /// The host mints a fresh self-signed certificate per session and pins it
    /// by hash in the SDP; chain building is meaningless, only the leaf's
    /// digest matters.
    static func leafMatchesPin(_ secTrust: sec_trust_t, pin: Data) -> Bool {
        let trust = sec_trust_copy_ref(secTrust).takeRetainedValue()
        guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate],
              let leaf = chain.first
        else { return false }
        let der = SecCertificateCopyData(leaf) as Data
        return Data(SHA256.hash(data: der)) == pin
    }
}

private func withConnectTimeout<T: Sendable>(
    _ timeout: Duration = ScreenTransport.connectTimeout,
    _ operation: @escaping @Sendable () async throws -> T
) async throws -> T {
    try await withThrowingTaskGroup(of: T.self) { group in
        group.addTask { try await operation() }
        group.addTask {
            try await Task.sleep(for: timeout)
            throw ScreenP2PError.directConnectFailed
        }
        guard let value = try await group.next() else {
            throw ScreenP2PError.directConnectFailed
        }
        group.cancelAll()
        return value
    }
}

/// Reassembly plus feedback accounting, shared between the datagram pump and
/// the 1 Hz feedback timer.
final class InputReliabilityBox: @unchecked Sendable {
    private struct Pending {
        var data: Data
        var attempts: UInt32
    }

    private let lock = NSLock()
    private var pending: [UInt64: Pending] = [:]

    func track(_ batch: ScreenWire.InputBatch, encoded: Data) {
        guard batch.containsRelease else { return }
        lock.withLock {
            pending[batch.sequence] = Pending(data: encoded, attempts: 0)
        }
    }

    func acknowledge(_ sequence: UInt64) {
        lock.withLock {
            pending = pending.filter { $0.key > sequence }
        }
    }

    func retries() -> [Data] {
        lock.withLock {
            var retries: [Data] = []
            for sequence in pending.keys.sorted() {
                guard var item = pending[sequence] else { continue }
                if item.attempts < 20 || item.attempts.isMultiple(of: 10) {
                    retries.append(item.data)
                }
                item.attempts &+= 1
                pending[sequence] = item
            }
            return retries
        }
    }
}

private final class ReassemblyBox: @unchecked Sendable {
    private let lock = NSLock()
    private let reassembler = ScreenWire.Reassembler()
    private var keyframes: UInt32 = 0
    private var reported: (complete: UInt64, dropped: UInt64, stale: UInt64) = (0, 0, 0)
    private var reportId: UInt64 = 0
    private var pendingPings: [UInt64: UInt64] = [:]
    private var latestRttMicros: UInt32?
    private var transportQueueDropped: UInt32 = 0
    private var stalledInflightIntervals: UInt8 = 0

    private let clock = ContinuousClock()
    private lazy var startedAt = clock.now
    /// Survives the feedback tick, unlike `latestRttMicros`: it paces
    /// keyframe requests between samples.
    private var pathRttMicros: UInt32?

    /// Every frame this fragment made ready, oldest first.
    func accept(
        _ fragment: ScreenWire.VideoFragment
    ) -> (frames: [ScreenWire.AssembledFrame], requestIDR: Bool, keyframeAck: UInt64?) {
        lock.withLock {
            var frames: [ScreenWire.AssembledFrame] = []
            var next = reassembler.accept(fragment)
            while let frame = next {
                if frame.keyframe { keyframes += 1 }
                frames.append(frame)
                next = reassembler.nextReady()
            }
            return (frames, pollKeyframeRequest(), reassembler.takeKeyframeAck())
        }
    }

    /// Caller holds `lock`.
    private func pollKeyframeRequest() -> Bool {
        reassembler.pollKeyframeRequest(
            now: clock.now - startedAt,
            rtt: pathRttMicros.map { .microseconds(Int64($0)) }
        )
    }

    func accept(_ probe: ScreenWire.Probe) -> ScreenWire.Probe? {
        lock.withLock {
            switch probe {
            case let .ping(nonce):
                return .pong(nonce)
            case let .pong(nonce):
                guard let sentAt = pendingPings.removeValue(forKey: nonce) else { return nil }
                let now = DispatchTime.now().uptimeNanoseconds
                let elapsed = now >= sentAt ? now - sentAt : 0
                latestRttMicros = UInt32(max(1, min(elapsed / 1_000, UInt64(UInt32.max))))
                pathRttMicros = latestRttMicros
                return nil
            case .configAck:
                return nil
            case .inputAck:
                return nil
            case .keyframeAck:
                return nil
            }
        }
    }

    func recordTransportQueueDrop() {
        lock.withLock {
            transportQueueDropped = transportQueueDropped == UInt32.max
                ? UInt32.max
                : transportQueueDropped + 1
        }
    }

    /// Per-interval deltas, mirroring the macOS viewer's feedback tick.
    func drainFeedback(
        pressure: ScreenWire.ViewerPressure = .init()
    ) -> (ping: ScreenWire.Probe, feedback: ScreenWire.Feedback, requestIDR: Bool) {
        lock.withLock {
            let completeDelta = reassembler.framesComplete - reported.complete
            if reassembler.inflightFrames > 0, completeDelta == 0 {
                stalledInflightIntervals = stalledInflightIntervals == UInt8.max
                    ? UInt8.max
                    : stalledInflightIntervals + 1
            } else {
                stalledInflightIntervals = 0
            }
            if stalledInflightIntervals >= 2, reassembler.abandonInflight() {
                stalledInflightIntervals = 0
            }
            // Also repeats a request the host may have lost or deferred.
            let requestIDR = pollKeyframeRequest()
            let feedback = ScreenWire.Feedback(
                intervalMillis: 1000,
                framesComplete: UInt32(truncatingIfNeeded: completeDelta),
                framesDropped: UInt32(truncatingIfNeeded: reassembler.framesDropped - reported.dropped),
                staleFragments: UInt32(truncatingIfNeeded: reassembler.staleFragments - reported.stale),
                keyframesSeen: keyframes,
                reportId: reportId,
                inflightFrames: reassembler.inflightFrames,
                decodeDropped: pressure.decodeDropped,
                renderDropped: pressure.renderDropped,
                queueDropped: pressure.queueDropped.addingReportingOverflow(
                    transportQueueDropped
                ).overflow ? UInt32.max : pressure.queueDropped + transportQueueDropped,
                decodeLatencyMicros: pressure.decodeLatencyMicros,
                rttMicros: latestRttMicros
            )
            reported = (
                reassembler.framesComplete, reassembler.framesDropped, reassembler.staleFragments
            )
            keyframes = 0
            latestRttMicros = nil
            transportQueueDropped = 0
            let ping = ScreenWire.Probe.ping(reportId)
            let now = DispatchTime.now().uptimeNanoseconds
            pendingPings = pendingPings.filter { now - $0.value < 10_000_000_000 }
            pendingPings[reportId] = now
            reportId &+= 1
            return (ping, feedback, requestIDR)
        }
    }
}

// MARK: - QUIC session

/// One QUIC connection: the viewer opens the control stream, speaks the
/// COMETSCR handshake, and requests an immediate IDR. Video fragments arrive
/// as datagrams (latest-wins reassembly); feedback returns at 1 Hz.
private final class QuicScreenSession: ScreenSession, @unchecked Sendable {
    let supportsInput = true
    private let connection: NetworkConnection<QUIC>
    private let control: QUIC.Stream<QUICStream>
    private let datagrams: QUIC.Datagrams<QUICDatagram>
    private let mailbox = ScreenMediaMailbox()
    private let inputReliability = InputReliabilityBox()
    private let pump: Task<Void, Never>

    func readMessage() async throws -> ScreenMediaMessage {
        try await mailbox.next()
    }

    func sendInput(_ batch: ScreenWire.InputBatch) async throws {
        let encoded = batch.encode()
        inputReliability.track(batch, encoded: encoded)
        for _ in 0..<(batch.containsRelease ? 3 : 1) {
            try await datagrams.send(encoded)
        }
    }

    func requestKeyframe() async throws {
        try await control.send(ScreenTransport.control(.keyframeRequest))
    }

    static func connect(
        host: String,
        port: UInt16,
        pinnedCertSHA256: Data,
        token: String,
        pressureProvider: @escaping @Sendable () -> ScreenWire.ViewerPressure
    ) async throws -> QuicScreenSession {
        guard let nwPort = NWEndpoint.Port(rawValue: port) else {
            throw ScreenP2PError.invalidOffer
        }
        let connection = NetworkConnection(
            to: .hostPort(host: NWEndpoint.Host(host), port: nwPort)
        ) {
            QUIC(alpn: [ScreenTransport.alpn])
                .maxDatagramFrameSize(65535)
                .tls.certificateValidator { _, secTrust in
                    ScreenTransport.leafMatchesPin(secTrust, pin: pinnedCertSHA256)
                }
        }
        let (control, datagrams) = try await withConnectTimeout {
            // The datagram channel must exist before the handshake lets the
            // host start sending; opened later, Network.framework often never
            // delivers the host's datagrams to it.
            let datagrams = try await connection.datagrams
            let stream = try await connection.openStream()
            try await stream.send(ScreenTransport.handshake(token: token))
            // Force an IDR so the picture starts now, not at the next
            // scheduled keyframe.
            try await stream.send(ScreenTransport.control(.keyframeRequest))
            return (stream, datagrams)
        }
        return QuicScreenSession(
            connection: connection,
            control: control,
            datagrams: datagrams,
            pressureProvider: pressureProvider
        )
    }

    private init(
        connection: NetworkConnection<QUIC>,
        control: QUIC.Stream<QUICStream>,
        datagrams: QUIC.Datagrams<QUICDatagram>,
        pressureProvider: @escaping @Sendable () -> ScreenWire.ViewerPressure
    ) {
        self.connection = connection
        self.control = control
        self.datagrams = datagrams
        let mailbox = self.mailbox
        let inputReliability = self.inputReliability
        pump = Task {
            do {
                let box = ReassemblyBox()
                try await withThrowingTaskGroup(of: Void.self) { group in
                    group.addTask {
                        try await Self.runControl(
                            control,
                            into: mailbox,
                            sendConfigAck: {
                                try await datagrams.send(
                                    ScreenWire.Probe.configAck.encode()
                                )
                            }
                        )
                    }
                    group.addTask {
                        while true {
                            let (datagram, _) = try await datagrams.receive()
                            if let cursor = ScreenWire.CursorPosition.decode(datagram) {
                                mailbox.yield(.cursorPosition(
                                    x: cursor.x, y: cursor.y, visible: cursor.visible
                                ))
                                continue
                            }
                            if let probe = ScreenWire.Probe.decode(datagram) {
                                if case let .inputAck(sequence) = probe {
                                    inputReliability.acknowledge(sequence)
                                    continue
                                }
                                if let response = box.accept(probe) {
                                    try await datagrams.send(response.encode())
                                }
                                continue
                            }
                            guard let fragment = ScreenWire.VideoFragment.decode(datagram)
                            else { continue }
                            let accepted = box.accept(fragment)
                            if accepted.requestIDR {
                                try await control.send(
                                    ScreenTransport.control(.keyframeRequest)
                                )
                            }
                            if let frameId = accepted.keyframeAck {
                                try await datagrams.send(
                                    ScreenWire.Probe.keyframeAck(frameId).encode()
                                )
                            }
                            for frame in accepted.frames {
                                let dropped = mailbox.yield(.frame(VideoFrame(
                                    frameId: frame.frameId,
                                    ptsMicros: frame.ptsMicros,
                                    keyframe: frame.keyframe,
                                    data: frame.data
                                )))
                                if dropped {
                                    box.recordTransportQueueDrop()
                                }
                            }
                        }
                    }
                    group.addTask {
                        while true {
                            try await Task.sleep(for: .seconds(1))
                            let report = box.drainFeedback(pressure: pressureProvider())
                            try await datagrams.send(report.ping.encode())
                            try await datagrams.send(report.feedback.encode())
                            if report.requestIDR {
                                try await control.send(
                                    ScreenTransport.control(.keyframeRequest)
                                )
                            }
                        }
                    }
                    group.addTask {
                        while true {
                            try await Task.sleep(for: .milliseconds(100))
                            for retry in inputReliability.retries() {
                                try await datagrams.send(retry)
                            }
                        }
                    }
                    // First child to return (goodbye/error) or throw
                    // (connection lost) tears the session down.
                    try await group.next()
                    group.cancelAll()
                }
                mailbox.finish()
            } catch {
                mailbox.finish(throwing: Task.isCancelled ? nil : error)
            }
        }
    }

    func stop() {
        pump.cancel()
        mailbox.finish()
    }

    deinit {
        pump.cancel()
        mailbox.finish()
    }

    /// Reads length-prefixed control messages until goodbye/error ends the
    /// session. Returning normally (not throwing) means a clean end.
    private static func runControl(
        _ control: QUIC.Stream<QUICStream>,
        into mailbox: ScreenMediaMailbox,
        sendConfigAck: @escaping @Sendable () async throws -> Void
    ) async throws {
        func receiveExact(_ count: Int) async throws -> Data {
            let (data, _) = try await control.receive(atLeast: count, atMost: count)
            guard data.count == count else { throw ScreenP2PError.closed }
            return data
        }
        while true {
            var header = WireReader(try await receiveExact(4))
            guard let rawLength = header.u32() else { throw ScreenP2PError.closed }
            let length = Int(rawLength)
            guard length > 0, length <= ScreenTransport.maxControlLength else {
                throw ScreenP2PError.closed
            }
            let body = try await receiveExact(length)
            guard let message = ScreenWire.ControlMessage.decode(body) else {
                throw ScreenP2PError.closed
            }
            switch message {
            case let .config(config):
                mailbox.beginConfiguration()
                mailbox.yield(.config(VideoConfiguration(
                    width: config.width,
                    height: config.height,
                    fps: config.fps,
                    parameterSets: config.parameterSets,
                    codec: config.codec
                )))
                try await sendConfigAck()
            case .goodbye:
                mailbox.yield(.goodbye)
                return
            case let .error(text):
                mailbox.yield(.error(text))
                return
            case .keyframeRequest, .hello:
                break
            }
        }
    }
}

// MARK: - Relay session

/// Per-interval feedback for the relay, which delivers whole frames: there is
/// no reassembly to account for, only frames, keyframes and the round trip.
private final class RelayStatsBox: @unchecked Sendable {
    private let lock = NSLock()
    private var framesComplete: UInt32 = 0
    private var keyframes: UInt32 = 0
    private var transportQueueDropped: UInt32 = 0
    private var reportId: UInt64 = 0
    private var pendingPings: [UInt64: UInt64] = [:]
    private var latestRttMicros: UInt32?
    private var configured = false

    var isConfigured: Bool { lock.withLock { configured } }

    func markConfigured() {
        lock.withLock { configured = true }
    }

    func record(keyframe: Bool, replacedPending: Bool) {
        lock.withLock {
            framesComplete &+= 1
            if keyframe { keyframes &+= 1 }
            if replacedPending { transportQueueDropped &+= 1 }
        }
    }

    func accept(_ probe: ScreenWire.Probe) -> ScreenWire.Probe? {
        lock.withLock {
            switch probe {
            case let .ping(nonce):
                return .pong(nonce)
            case let .pong(nonce):
                guard let sentAt = pendingPings.removeValue(forKey: nonce) else { return nil }
                let now = DispatchTime.now().uptimeNanoseconds
                let elapsed = now >= sentAt ? now - sentAt : 0
                latestRttMicros = UInt32(max(1, min(elapsed / 1_000, UInt64(UInt32.max))))
                return nil
            case .configAck, .inputAck, .keyframeAck:
                return nil
            }
        }
    }

    func drainFeedback(
        pressure: ScreenWire.ViewerPressure
    ) -> (ping: ScreenWire.Probe, feedback: ScreenWire.Feedback) {
        lock.withLock {
            let queueDropped = pressure.queueDropped.addingReportingOverflow(transportQueueDropped)
            let feedback = ScreenWire.Feedback(
                intervalMillis: 1000,
                framesComplete: framesComplete,
                framesDropped: 0,
                staleFragments: 0,
                keyframesSeen: keyframes,
                reportId: reportId,
                decodeDropped: pressure.decodeDropped,
                renderDropped: pressure.renderDropped,
                queueDropped: queueDropped.overflow ? UInt32.max : queueDropped.partialValue,
                decodeLatencyMicros: pressure.decodeLatencyMicros,
                rttMicros: latestRttMicros
            )
            framesComplete = 0
            keyframes = 0
            transportQueueDropped = 0
            latestRttMicros = nil
            let ping = ScreenWire.Probe.ping(reportId)
            let now = DispatchTime.now().uptimeNanoseconds
            pendingPings = pendingPings.filter { now - $0.value < 10_000_000_000 }
            pendingPings[reportId] = now
            reportId &+= 1
            return (ping, feedback)
        }
    }
}

/// The edge's relay room (`GET /screen/:sessionId/ws?role=viewer`), for when
/// no direct path reaches the host. The WebSocket is authenticated as this
/// account; the session token rides a `hello` instead of COMETSCR. Messages
/// use the relay framing (`ScreenWire.RelayFrame`): control, datagrams, and
/// whole frames, so nothing is reassembled. The host may join after us, so
/// the hello repeats until its config arrives.
private final class RelayScreenSession: ScreenSession, @unchecked Sendable {
    let supportsInput = true
    private let session: URLSession
    private let socket: URLSessionWebSocketTask
    private let mailbox = ScreenMediaMailbox()
    private let pump: Task<Void, Never>

    func readMessage() async throws -> ScreenMediaMessage {
        try await mailbox.next()
    }

    func sendInput(_ batch: ScreenWire.InputBatch) async throws {
        try await Self.send(.datagram(batch.encode()), on: socket)
    }

    func requestKeyframe() async throws {
        try await Self.send(.control(.keyframeRequest), on: socket)
    }

    static func connect(
        room: URL,
        bearer: String,
        token: String,
        pressureProvider: @escaping @Sendable () -> ScreenWire.ViewerPressure
    ) async throws -> RelayScreenSession {
        guard var components = URLComponents(url: room, resolvingAgainstBaseURL: false) else {
            throw ScreenP2PError.invalidOffer
        }
        components.queryItems = [URLQueryItem(name: "role", value: "viewer")]
        guard let url = components.url else { throw ScreenP2PError.invalidOffer }
        var request = URLRequest(url: url)
        request.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization")
        let session = URLSession(configuration: .ephemeral)
        let socket = session.webSocketTask(with: request)
        socket.maximumMessageSize = ScreenWire.relayVideoHeaderLength + ScreenWire.maxFrameLength
        socket.resume()
        do {
            // The first send completes once the upgrade does; a refused
            // bearer fails it.
            try await withConnectTimeout {
                try await Self.send(.control(.hello(token: token)), on: socket)
            }
        } catch {
            socket.cancel(with: .goingAway, reason: nil)
            session.invalidateAndCancel()
            throw error
        }
        return RelayScreenSession(
            session: session, socket: socket, token: token, pressureProvider: pressureProvider
        )
    }

    private init(
        session: URLSession,
        socket: URLSessionWebSocketTask,
        token: String,
        pressureProvider: @escaping @Sendable () -> ScreenWire.ViewerPressure
    ) {
        self.session = session
        self.socket = socket
        let mailbox = self.mailbox
        pump = Task {
            let stats = RelayStatsBox()
            do {
                try await withThrowingTaskGroup(of: Void.self) { group in
                    group.addTask {
                        try await Self.receive(from: socket, into: mailbox, stats: stats)
                    }
                    group.addTask {
                        while true {
                            try await Task.sleep(for: .seconds(1))
                            if !stats.isConfigured {
                                try await Self.send(.control(.hello(token: token)), on: socket)
                            }
                            let report = stats.drainFeedback(pressure: pressureProvider())
                            try await Self.send(.datagram(report.ping.encode()), on: socket)
                            try await Self.send(.datagram(report.feedback.encode()), on: socket)
                        }
                    }
                    try await group.next()
                    group.cancelAll()
                }
                mailbox.finish()
            } catch {
                mailbox.finish(throwing: Task.isCancelled ? nil : error)
            }
        }
    }

    func stop() {
        pump.cancel()
        socket.cancel(with: .normalClosure, reason: nil)
        session.invalidateAndCancel()
        mailbox.finish()
    }

    deinit {
        pump.cancel()
        socket.cancel(with: .normalClosure, reason: nil)
        session.invalidateAndCancel()
        mailbox.finish()
    }

    private static func send(
        _ frame: ScreenWire.RelayFrame,
        on socket: URLSessionWebSocketTask
    ) async throws {
        try await socket.send(.data(frame.encode()))
    }

    /// Reads relay messages until goodbye/error ends the session. Returning
    /// normally (not throwing) means a clean end.
    private static func receive(
        from socket: URLSessionWebSocketTask,
        into mailbox: ScreenMediaMailbox,
        stats: RelayStatsBox
    ) async throws {
        while true {
            // Text is the room's keepalive ("pong"); only binary carries media.
            guard case let .data(data) = try await socket.receive(),
                  let frame = ScreenWire.RelayFrame.decode(data)
            else { continue }
            switch frame {
            case let .control(.config(config)):
                stats.markConfigured()
                mailbox.beginConfiguration()
                mailbox.yield(.config(VideoConfiguration(
                    width: config.width,
                    height: config.height,
                    fps: config.fps,
                    parameterSets: config.parameterSets,
                    codec: config.codec
                )))
            case .control(.goodbye):
                mailbox.yield(.goodbye)
                return
            case let .control(.error(text)):
                mailbox.yield(.error(text))
                return
            case .control(.keyframeRequest), .control(.hello), .presence:
                break
            case let .video(frame):
                let replaced = mailbox.yield(.frame(VideoFrame(
                    frameId: frame.frameId,
                    ptsMicros: frame.ptsMicros,
                    keyframe: frame.keyframe,
                    data: frame.data
                )))
                stats.record(keyframe: frame.keyframe, replacedPending: replaced)
            case let .datagram(datagram):
                if let cursor = ScreenWire.CursorPosition.decode(datagram) {
                    mailbox.yield(.cursorPosition(x: cursor.x, y: cursor.y, visible: cursor.visible))
                } else if let probe = ScreenWire.Probe.decode(datagram),
                          let response = stats.accept(probe) {
                    try await send(.datagram(response.encode()), on: socket)
                }
            }
        }
    }
}

// MARK: - TCP fallback session

/// Legacy length-prefixed protocol (kind + u32 length + body) for hosts that
/// don't offer QUIC, carried over NetworkConnection instead of CFStream.
private final class TcpScreenSession: ScreenSession, @unchecked Sendable {
    let supportsInput = false
    private let connection: NetworkConnection<TCP>
    private let mailbox = ScreenMediaMailbox()
    private let pump: Task<Void, Never>

    func readMessage() async throws -> ScreenMediaMessage {
        try await mailbox.next()
    }

    func sendInput(_ batch: ScreenWire.InputBatch) async throws {
        // The legacy protocol is one-way; input silently drops.
    }

    func requestKeyframe() async throws {
        try await connection.send(ScreenTransport.control(.keyframeRequest))
    }

    static func connect(host: String, port: UInt16, token: String) async throws -> TcpScreenSession {
        guard let nwPort = NWEndpoint.Port(rawValue: port) else {
            throw ScreenP2PError.invalidOffer
        }
        let connection = NetworkConnection(
            to: .hostPort(host: NWEndpoint.Host(host), port: nwPort)
        ) {
            TCP()
        }
        try await withConnectTimeout {
            try await connection.send(ScreenTransport.handshake(token: token))
        }
        return TcpScreenSession(connection: connection)
    }

    private init(connection: NetworkConnection<TCP>) {
        self.connection = connection
        let mailbox = self.mailbox
        pump = Task {
            do {
                while true {
                    let message = try await Self.readMessage(connection)
                    if case .config = message {
                        mailbox.beginConfiguration()
                    }
                    mailbox.yield(message)
                    if case .goodbye = message { break }
                    if case .error = message { break }
                }
                mailbox.finish()
            } catch {
                mailbox.finish(throwing: Task.isCancelled ? nil : error)
            }
        }
    }

    func stop() {
        pump.cancel()
        mailbox.finish()
    }

    deinit {
        pump.cancel()
        mailbox.finish()
    }

    private static func readMessage(
        _ connection: NetworkConnection<TCP>
    ) async throws -> ScreenMediaMessage {
        func receiveExact(_ count: Int) async throws -> Data {
            let (data, _) = try await connection.receive(atLeast: count, atMost: count)
            guard data.count == count else { throw ScreenP2PError.closed }
            return data
        }
        var header = WireReader(try await receiveExact(5))
        guard let kind = header.u8(), let rawLength = header.u32() else {
            throw ScreenP2PError.closed
        }
        let length = Int(rawLength)
        guard length <= ScreenTransport.maxTcpPayload else { throw ScreenP2PError.closed }
        let body = length == 0 ? Data() : try await receiveExact(length)
        switch kind {
        case 1:
            let obj = try JSONSerialization.jsonObject(with: body) as? [String: Any]
            let codec: ScreenWire.Codec = (obj?["codec"] as? String) == "hevc" ? .hevc : .h264
            let width = (obj?["width"] as? NSNumber)?.uint32Value ?? 0
            let height = (obj?["height"] as? NSNumber)?.uint32Value ?? 0
            let fps = (obj?["fps"] as? NSNumber)?.uint16Value ?? 0
            let sets = (obj?["parameterSets"] as? [String] ?? []).compactMap {
                Data(base64Encoded: $0)
            }
            return .config(VideoConfiguration(
                width: width, height: height, fps: fps, parameterSets: sets, codec: codec
            ))
        case 2:
            var reader = WireReader(body)
            guard let frameId = reader.u64(), let pts = reader.u64(), let key = reader.u8() else {
                throw ScreenP2PError.closed
            }
            return .frame(VideoFrame(
                frameId: frameId, ptsMicros: pts, keyframe: key != 0, data: reader.rest()
            ))
        case 3:
            return .goodbye
        case 4:
            return .error(String(data: body, encoding: .utf8) ?? "error")
        default:
            throw ScreenP2PError.closed
        }
    }
}

// MARK: - Helpers

private extension Data {
    init?(hexEncoded hex: String) {
        guard hex.count.isMultiple(of: 2) else { return nil }
        var data = Data(capacity: hex.count / 2)
        var index = hex.startIndex
        while index < hex.endIndex {
            let next = hex.index(index, offsetBy: 2)
            guard let byte = UInt8(hex[index..<next], radix: 16) else { return nil }
            data.append(byte)
            index = next
        }
        self = data
    }

    mutating func appendBigEndian<T: FixedWidthInteger>(_ value: T) {
        Swift.withUnsafeBytes(of: value.bigEndian) { append(contentsOf: $0) }
    }
}
