// Screen-share signalling over the host bridge (`HostRelay`, through the Rust
// core's relay links). Media never rides these links: the offer's SDP points
// the viewer at the host directly, or at the edge's screen relay room.

import Foundation

struct ScreenSignalling {
    let relay: HostRelay

    func capability() async -> ScreenCapability? {
        try? await relay.call(method: "GetScreenCapability")
    }

    func listDisplays() async -> ListDisplaysResult? {
        try? await relay.call(method: "ListDisplays")
    }

    /// One standalone keyframe of the host's screen. A host with sharing
    /// turned off throws its opt-in error (`ScreenShareFailure` reads it).
    func captureFrame() async throws -> ScreenSnapshot {
        try await relay.call(method: "CaptureScreenFrame")
    }

    /// `viewport` asks for a display made to fit a view of that size instead of
    /// a mirror of `displayId`. A host that can't make one mirrors anyway; the
    /// reply's `virtualDisplay` says which happened. `fitPhysical` has the
    /// monitor `displayId` names (else the main one) mirror that display; the
    /// reply's `fittedMirror` says whether it does.
    func startScreen(
        preview: Bool,
        displayId: UInt32?,
        viewport: CGSize? = nil,
        fitPhysical: Bool = false
    ) async throws -> ScreenStart {
        var params: [String: Any] = [:]
        if let displayId { params["displayId"] = displayId }
        if let viewport { params["viewport"] = Self.viewportParams(viewport) }
        if viewport != nil, fitPhysical { params["fitPhysical"] = true }
        return try await relay.call(method: preview ? "StartScreenPreview" : "StartScreenShare", params: params)
    }

    /// Refit a share's own display to a view that changed size. Nil when the
    /// host refuses (the share ended, or it mirrors).
    func resizeDisplay(sessionId: String, viewport: CGSize) async -> ScreenVirtualDisplay? {
        let params: [String: Any] = ["sessionId": sessionId, "viewport": Self.viewportParams(viewport)]
        return try? await relay.call(method: "ResizeScreenDisplay", params: params)
    }

    static func viewportParams(_ viewport: CGSize) -> [String: Any] {
        ["width": Int(viewport.width.rounded()), "height": Int(viewport.height.rounded())]
    }

    func stopScreen(preview: Bool, sessionId: String?) async {
        var params: [String: Any] = [:]
        if let sessionId { params["sessionId"] = sessionId }
        _ = try? await relay.call(method: preview ? "StopScreenPreview" : "StopScreenShare", params: params) as OkReply
    }

    func sendScreenAnswer(sessionId: String, sdp: String) async {
        let params: [String: Any] = [
            "sessionId": sessionId,
            "answer": ["type": "answer", "sdp": sdp],
        ]
        _ = try? await relay.call(method: "ScreenAnswer", params: params) as SessionDescription
    }
}

extension AppModel {
    /// Screen RPCs to `deviceId`; nil while signed out or in the demo (it has
    /// no host to share).
    func screenSignalling(for deviceId: String) -> ScreenSignalling? {
        guard !isDemo else { return nil }
        return hostRelay(for: deviceId).map(ScreenSignalling.init)
    }

    /// Capture is macOS-only; other hosts would only ever answer with a
    /// refusal, so they get no screen entry.
    func canShowScreen(of deviceId: String) -> Bool {
        client?.devices().contains { $0.id == deviceId && ["macos", "darwin"].contains($0.platform) } ?? false
    }
}
