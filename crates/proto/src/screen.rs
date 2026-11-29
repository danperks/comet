//! Screen-share signaling types (SDP/ICE) and capability sidecar.
//!
//! Media itself is **not** on this wire: DeviceRoom carries these tiny
//! envelopes so peers can dial P2P. Video never rides the edge.
//!
//! The SDP dialect (`s=comet-screen`, `TCP/COMET`, `a=comet-quic`,
//! `a=comet-cert-sha256`) keeps its original spelling: it is a wire contract
//! the iOS viewer already parses. Later additions are `a=` lines older
//! viewers skip: `a=comet-quic-srflx:<ip>:<port>` (the QUIC socket's own
//! public mapping) and `a=comet-relay:<wss url>` (the edge relay, the media
//! path of last resort).

use serde::{Deserialize, Serialize};

/// Public STUN used to discover a server-reflexive candidate.
pub const STUN_SERVER: &str = "stun.l.google.com:19302";

/// Screen RPC method names. Same wire strings the iOS viewer sends.
pub mod methods {
    /// Screen capture capability sidecar. Relay-forwardable.
    pub const GET_SCREEN_CAPABILITY: &str = "GetScreenCapability";
    /// Displays this host can capture. Relay-forwardable.
    pub const LIST_DISPLAYS: &str = "ListDisplays";
    pub const START_SCREEN_SHARE: &str = "StartScreenShare";
    pub const STOP_SCREEN_SHARE: &str = "StopScreenShare";
    /// The viewer's view changed size: make the share's virtual display fit
    /// it again. Relay-forwardable. Hosts older than virtual displays answer
    /// "unknown method", which a viewer that only calls this for a share
    /// started with a [`super::ScreenViewport`] never sees.
    pub const RESIZE_SCREEN_DISPLAY: &str = "ResizeScreenDisplay";
    /// Running GUI apps and their windows on the host, with the currently
    /// staged window (if any) marked. Relay-forwardable.
    pub const LIST_SCREEN_APPS: &str = "ListScreenApps";
    /// Stage a single app window onto the active virtual-display share, or
    /// restore the currently staged window when `pid` is absent.
    /// Relay-forwardable.
    pub const FOCUS_SCREEN_APP: &str = "FocusScreenApp";
    pub const START_SCREEN_PREVIEW: &str = "StartScreenPreview";
    pub const STOP_SCREEN_PREVIEW: &str = "StopScreenPreview";
    /// One decodable still (keyframe + parameter sets), no session left
    /// running. Relay-forwardable.
    pub const CAPTURE_SCREEN_FRAME: &str = "CaptureScreenFrame";
    pub const SCREEN_OFFER: &str = "ScreenOffer";
    pub const SCREEN_ANSWER: &str = "ScreenAnswer";
    pub const SCREEN_ICE: &str = "ScreenIce";
    /// Viewer side, local to the calling engine: dial the offered host.
    pub const CONNECT_SCREEN: &str = "ConnectScreen";
    pub const WATCH_SCREEN: &str = "WatchScreen";
    pub const DISCONNECT_SCREEN: &str = "DisconnectScreen";
    /// Viewer side, local to the calling engine: pointer and key events for
    /// the host of a connected view ([`super::ScreenInputBatch`]). They ride
    /// the view's own QUIC link; a view that cannot carry input (the TCP
    /// fallback, this machine's own screen) answers `delivered: false`.
    pub const SEND_SCREEN_INPUT: &str = "SendScreenInput";
    /// Viewer side, local: what a client that decodes a view's frames itself
    /// saw ([`super::ScreenViewFeedback`]), folded into the view's next
    /// feedback to the host. How a viewer asks for a keyframe.
    pub const SCREEN_VIEW_FEEDBACK: &str = "ScreenViewFeedback";
    /// This device's host opt-in ([`super::ScreenShareSettings`]). Never
    /// relay-forwarded, and refused when it arrives over the relay: only the
    /// machine being shared can turn sharing on.
    pub const GET_SCREEN_SHARE_SETTINGS: &str = "GetScreenShareSettings";
    pub const SET_SCREEN_SHARE_SETTINGS: &str = "SetScreenShareSettings";
}

/// Error text a host answers with while its opt-in is off. Viewers match on
/// [`SHARING_OFF_MARKER`] to show it as-is.
pub const SHARING_OFF_ERROR: &str = "screen sharing is off on this device: turn on \
     \"Allow screen sharing from my other devices\" in its Settings";
pub const SHARING_OFF_MARKER: &str = "screen sharing is off";

/// Per-device host opt-in. Off by default: nothing can capture this
/// device's screen or drive its input until the user at it says so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenShareSettings {
    #[serde(default)]
    pub allow_remote: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenRole {
    Preview,
    Share,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenPermission {
    Granted,
    Denied,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenCapability {
    /// Platform has a capture backend (macOS today).
    pub supported: bool,
    pub permission: ScreenPermission,
    /// How many displays the host can name. `0` on deny / unsupported / headless.
    #[serde(default)]
    pub display_count: u32,
    /// `supported && permission == granted && display_count > 0`.
    /// Old hosts that omit `displayCount` may still set this true.
    pub can_share: bool,
}

impl ScreenCapability {
    #[must_use]
    pub fn unsupported() -> Self {
        Self {
            supported: false,
            permission: ScreenPermission::Unsupported,
            display_count: 0,
            can_share: false,
        }
    }

    #[must_use]
    pub fn denied() -> Self {
        Self {
            supported: true,
            permission: ScreenPermission::Denied,
            display_count: 0,
            can_share: false,
        }
    }

    #[must_use]
    pub fn granted(display_count: u32) -> Self {
        Self {
            supported: true,
            permission: ScreenPermission::Granted,
            display_count,
            can_share: display_count > 0,
        }
    }

    #[must_use]
    pub fn from_permission(granted: bool) -> Self {
        if granted {
            Self::granted(0)
        } else {
            Self::denied()
        }
    }
}

/// Omit the Screen card / View screen / preview tile.
///
/// Hidden when the host cannot capture (Linux, no displays, unsupported).
/// TCC-denied on a capture-capable Mac stays visible so we can ask to Allow.
#[must_use]
pub fn hide_screen_ui(cap: &ScreenCapability) -> bool {
    if cap.permission == ScreenPermission::Denied {
        return false;
    }
    if cap.can_share {
        return false;
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenDisplay {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub is_default: bool,
    /// A display this host made for a share ([`ScreenVirtualDisplay`]), not a
    /// monitor. A viewer asking "does the host have a screen to mirror" must
    /// not count it.
    #[serde(default)]
    pub is_virtual: bool,
}

/// The size of the view a share is shown in, in the viewer's own points.
///
/// Sent with `StartScreenShare` to ask for a display made to fit that view
/// instead of a copy of a monitor (with `"fitPhysical": true` as well, a
/// monitor mirrors that display while the share runs; see
/// [`ListDisplaysResult::fitted_mirror`]), and with `ResizeScreenDisplay` when the
/// view changes (rotation, a fold, split view). The host decides the display's
/// resolution from it; see `docs/screen-share.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenViewport {
    pub width: u32,
    pub height: u32,
    /// The view is a desktop window, seen at arm's length like the host's own
    /// monitor: the display gets one point per view point instead of the
    /// handheld rule's denser desktop. Absent from phones and older viewers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub desktop: bool,
}

impl ScreenViewport {
    /// A handheld viewer's view.
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            desktop: false,
        }
    }

    /// A desktop window's view.
    #[must_use]
    pub const fn desktop(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            desktop: true,
        }
    }
}

/// The display a host made for a share: `width × height` points, rendered at
/// `scale` pixels per point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenVirtualDisplay {
    pub width: u32,
    pub height: u32,
    pub scale: u32,
}

/// `ResizeScreenDisplay` params. The reply is the [`ScreenVirtualDisplay`] the
/// share is moving to; the video follows once the host has made it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResizeScreenDisplay {
    pub session_id: String,
    pub viewport: ScreenViewport,
}

/// `ListScreenApps` params. When `session_id` names a live virtual-display
/// share, the currently staged window (if any) is marked `staged: true`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListScreenAppsParams {
    #[serde(default)]
    pub session_id: Option<String>,
}

/// `ListScreenApps` reply: running regular GUI apps on the host and whether
/// Accessibility permission is granted for window staging.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListScreenAppsResult {
    pub apps: Vec<ScreenApp>,
    pub accessibility_granted: bool,
}

/// One running GUI application on the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenApp {
    pub pid: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub name: String,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png: Option<String>,
    #[serde(default)]
    pub windows: Vec<ScreenAppWindow>,
}

/// One standard window belonging to a [`ScreenApp`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenAppWindow {
    pub window_id: u32,
    pub title: String,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default)]
    pub staged: bool,
}

/// `FocusScreenApp` params. With `pid: Some(pid)`, stage that app's window
/// (or its primary standard window when `window_id` is omitted) onto the
/// session's virtual display. With `pid: None`, restore any staged window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusScreenAppParams {
    pub session_id: String,
    #[serde(default)]
    pub pid: Option<i32>,
    #[serde(default)]
    pub window_id: Option<u32>,
}

/// `FocusScreenApp` reply describing the staged window, or `staged: false`
/// after unstaging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusScreenAppResult {
    pub staged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
}

/// One still frame grabbed on page open, carried on its own.
///
/// Same wire shape as a WatchScreen item so a viewer decodes it with the
/// stream decoder: the H.264 keyframe plus the SPS/PPS it needs to stand
/// alone. There is no session behind it — the capture is already stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenSnapshot {
    /// `"h264"` or `"hevc"`.
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub pts_micros: u64,
    /// Always true — a still that is not a keyframe cannot be decoded alone.
    pub keyframe: bool,
    /// Base64 Annex-B access unit.
    pub data: String,
    /// Base64 parameter sets (SPS/PPS for H.264; VPS/SPS/PPS for HEVC).
    pub parameter_sets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListDisplaysResult {
    pub displays: Vec<ScreenDisplay>,
    pub capability: ScreenCapability,
    /// This host can make a display for a share: `StartScreenShare` honours a
    /// [`ScreenViewport`]. False on platforms without virtual displays, and
    /// absent from hosts that predate them, which mirror whatever is asked.
    /// True even with no monitor attached, when `capability.can_share` is not.
    #[serde(default)]
    pub virtual_displays: bool,
    /// This host can also point a monitor at that display while the share
    /// runs ("Mirror, fitted"): `StartScreenShare` honours `fitPhysical`
    /// alongside a [`ScreenViewport`]. Never on a headless host, and absent
    /// from hosts that predate it. Viewers offer the mode only when it is set.
    #[serde(default)]
    pub fitted_mirror: bool,
}

/// WebRTC-shaped session description. `sdp` is Zeron's screen SDP
/// (`m=application … TCP/COMET`), not a browser video m-line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDescription {
    #[serde(rename = "type")]
    pub typ: String,
    pub sdp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceCandidate {
    pub candidate: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_mid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_m_line_index: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenOffer {
    pub session_id: String,
    pub role: ScreenRole,
    pub offer: SessionDescription,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenAnswer {
    pub session_id: String,
    pub answer: SessionDescription,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenIce {
    pub session_id: String,
    pub candidate: IceCandidate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenStart {
    pub session_id: String,
    pub role: ScreenRole,
    pub offer: SessionDescription,
    /// Set when the share shows a display the host made for it. Absent when it
    /// mirrors a monitor, which is all an older host does whatever was asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_display: Option<ScreenVirtualDisplay>,
    /// The share's display is also on one of the host's monitors, which
    /// mirrors it. Absent otherwise, and from hosts that ignore `fitPhysical`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fitted_mirror: bool,
}

/// Modifier bits of a [`ScreenInput::Key`], the screen wire's own
/// (`zeron_screen_wire::modifiers`): the macOS event flags the host sets.
pub mod input_modifiers {
    pub const SHIFT: u16 = 1 << 0;
    pub const CONTROL: u16 = 1 << 1;
    pub const OPTION: u16 = 1 << 2;
    pub const COMMAND: u16 = 1 << 3;
    pub const CAPS_LOCK: u16 = 1 << 4;
    pub const FUNCTION: u16 = 1 << 5;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenPointerButton {
    Left,
    Right,
    Middle,
}

/// One remote-control event for a view's host, as `SendScreenInput` carries
/// it (`zeron_screen_wire::InputEvent` in JSON). Positions are normalized to
/// the shared frame: `0.0..=1.0` on both axes, origin top-left.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ScreenInput {
    PointerMove {
        x: f32,
        y: f32,
    },
    PointerButton {
        button: ScreenPointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    /// Deltas in lines; positive `dy` scrolls content up.
    Scroll {
        dx: f32,
        dy: f32,
        x: f32,
        y: f32,
    },
    /// `keycode` is a macOS virtual keycode (kVK_*); `modifiers` are
    /// [`input_modifiers`] bits.
    Key {
        keycode: u16,
        pressed: bool,
        modifiers: u16,
    },
}

/// `SendScreenInput` params: events for the host of view `session_id`, in
/// the order they happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenInputBatch {
    pub session_id: String,
    pub events: Vec<ScreenInput>,
}

/// `ScreenViewFeedback` params: what a client decoding view `session_id`'s
/// frames saw since it last said. Every field but the id may be left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenViewFeedback {
    pub session_id: String,
    /// The decoder cannot go on without a keyframe.
    #[serde(default)]
    pub keyframe: bool,
    /// Frames that reached the decoder and made no picture.
    #[serde(default)]
    pub decode_dropped: u32,
    /// Pictures replaced before they were shown.
    #[serde(default)]
    pub render_dropped: u32,
    /// The slowest decode, in microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decode_latency_micros: Option<u32>,
}

/// Parsed listen candidates carried in Zeron screen SDP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenEndpoint {
    pub session_id: String,
    pub token: String,
    pub port: u16,
    pub candidates: Vec<SocketCandidate>,
    /// QUIC listener advertised alongside the TCP fallback, with the SHA-256
    /// of the host's self-signed certificate (hex) for pinning. Present only
    /// when the host offers QUIC.
    pub quic: Option<QuicOffer>,
    /// The host's edge relay room (`wss://…/screen/{session}/ws`): where a
    /// viewer goes when no direct path answers. Absent from hosts without an
    /// edge and from hosts that predate the relay.
    pub relay_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuicOffer {
    pub port: u16,
    pub cert_sha256_hex: String,
    /// The QUIC socket's public address as STUN saw it from that very
    /// socket: behind a NAT that does not keep the local port, dialing the
    /// public IP at [`Self::port`] goes nowhere, this does.
    pub srflx: Option<std::net::SocketAddrV4>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketCandidate {
    pub ip: String,
    pub port: u16,
    pub kind: CandidateKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CandidateKind {
    Host,
    Srflx,
}

/// Build a Zeron screen SDP the host listens on.
#[must_use]
pub fn encode_screen_sdp(
    session_id: &str,
    token: &str,
    port: u16,
    quic: Option<&QuicOffer>,
    candidates: &[SocketCandidate],
) -> String {
    encode_screen_sdp_relayed(session_id, token, port, quic, candidates, None)
}

/// [`encode_screen_sdp`], also naming the edge relay room viewers fall back to.
#[must_use]
pub fn encode_screen_sdp_relayed(
    session_id: &str,
    token: &str,
    port: u16,
    quic: Option<&QuicOffer>,
    candidates: &[SocketCandidate],
    relay_url: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str("v=0\r\n");
    out.push_str(&format!("o=- {session_id} 0 IN IP4 0.0.0.0\r\n"));
    out.push_str("s=comet-screen\r\n");
    out.push_str("t=0 0\r\n");
    out.push_str(&format!("a=ice-ufrag:{session_id}\r\n"));
    out.push_str(&format!("a=ice-pwd:{token}\r\n"));
    out.push_str(&format!("m=application {port} TCP/COMET 0\r\n"));
    out.push_str("c=IN IP4 0.0.0.0\r\n");
    out.push_str("a=setup:passive\r\n");
    out.push_str("a=mid:0\r\n");
    if let Some(quic) = quic {
        out.push_str(&format!("a=comet-quic:{}\r\n", quic.port));
        out.push_str(&format!("a=comet-cert-sha256:{}\r\n", quic.cert_sha256_hex));
        if let Some(srflx) = quic.srflx {
            out.push_str(&format!("a=comet-quic-srflx:{srflx}\r\n"));
        }
    }
    if let Some(url) = relay_url.filter(|url| !url.is_empty() && !url.contains(['\r', '\n'])) {
        out.push_str(&format!("a=comet-relay:{url}\r\n"));
    }
    for (i, cand) in candidates.iter().enumerate() {
        let typ = match cand.kind {
            CandidateKind::Host => "host",
            CandidateKind::Srflx => "srflx",
        };
        out.push_str(&format!(
            "a=candidate:{} 1 TCP {} {} {} typ {typ} tcptype passive\r\n",
            i + 1,
            2130706431u32.saturating_sub((i as u32) * 1000),
            cand.ip,
            cand.port
        ));
    }
    out
}

/// Parse session id, token, and socket candidates from Zeron screen SDP.
pub fn parse_screen_sdp(sdp: &str) -> Option<ScreenEndpoint> {
    let mut session_id = None;
    let mut token = None;
    let mut port = 0u16;
    let mut quic_port = None;
    let mut cert_sha256_hex = None;
    let mut quic_srflx = None;
    let mut relay_url = None;
    let mut candidates = Vec::new();
    for raw in sdp.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("o=- ") {
            session_id = rest.split_whitespace().next().map(str::to_string);
        } else if let Some(rest) = line.strip_prefix("a=ice-ufrag:") {
            session_id = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("a=ice-pwd:") {
            token = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("m=application ") {
            port = rest
                .split_whitespace()
                .next()
                .and_then(|p| p.parse().ok())
                .unwrap_or(port);
        } else if let Some(rest) = line.strip_prefix("a=comet-quic-srflx:") {
            quic_srflx = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("a=comet-relay:") {
            relay_url = Some(rest.trim().to_string())
                .filter(|url| url.starts_with("wss://") || url.starts_with("ws://"));
        } else if let Some(rest) = line.strip_prefix("a=comet-quic:") {
            quic_port = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("a=comet-cert-sha256:") {
            cert_sha256_hex = Some(rest.trim().to_string()).filter(|s| !s.is_empty());
        } else if let Some(rest) = line.strip_prefix("a=candidate:") {
            if let Some(cand) = parse_candidate_line(rest) {
                candidates.push(cand);
            }
        }
    }
    let session_id = session_id.filter(|s| !s.is_empty())?;
    let token = token.filter(|s| !s.is_empty())?;
    if port == 0 {
        port = candidates.first().map(|c| c.port).unwrap_or(0);
    }
    if port == 0 || candidates.is_empty() {
        return None;
    }
    let quic = match (quic_port, cert_sha256_hex) {
        (Some(port), Some(cert_sha256_hex)) => Some(QuicOffer {
            port,
            cert_sha256_hex,
            srflx: quic_srflx,
        }),
        _ => None,
    };
    Some(ScreenEndpoint {
        session_id,
        token,
        port,
        candidates,
        quic,
        relay_url,
    })
}

fn parse_candidate_line(rest: &str) -> Option<SocketCandidate> {
    // `{foundation} 1 TCP {priority} {ip} {port} typ {kind} …`
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() < 8 {
        return None;
    }
    let ip = parts[4].to_string();
    let port = parts[5].parse().ok()?;
    let typ = parts.get(7).copied().unwrap_or("host");
    let kind = match typ {
        "srflx" => CandidateKind::Srflx,
        _ => CandidateKind::Host,
    };
    Some(SocketCandidate { ip, port, kind })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdp_round_trips_session_and_candidates() {
        let candidates = vec![
            SocketCandidate {
                ip: "192.168.1.20".into(),
                port: 49152,
                kind: CandidateKind::Host,
            },
            SocketCandidate {
                ip: "203.0.113.4".into(),
                port: 49152,
                kind: CandidateKind::Srflx,
            },
        ];
        let sdp = encode_screen_sdp("sess-1", "tok-secret", 49152, None, &candidates);
        let parsed = parse_screen_sdp(&sdp).expect("parse");
        assert_eq!(parsed.session_id, "sess-1");
        assert_eq!(parsed.token, "tok-secret");
        assert_eq!(parsed.port, 49152);
        assert_eq!(parsed.candidates, candidates);
        assert_eq!(parsed.quic, None);
    }

    #[test]
    fn sdp_round_trips_quic_offer() {
        let candidates = vec![SocketCandidate {
            ip: "192.168.1.20".into(),
            port: 49152,
            kind: CandidateKind::Host,
        }];
        let quic = QuicOffer {
            port: 49153,
            cert_sha256_hex: "ab".repeat(32),
            srflx: None,
        };
        let sdp = encode_screen_sdp("sess-1", "tok", 49152, Some(&quic), &candidates);
        let parsed = parse_screen_sdp(&sdp).expect("parse");
        assert_eq!(parsed.quic, Some(quic));
        assert_eq!(parsed.port, 49152);
        assert_eq!(parsed.relay_url, None);
        assert!(!sdp.contains("comet-relay") && !sdp.contains("comet-quic-srflx"));
    }

    #[test]
    fn sdp_round_trips_relay_and_quic_mapping() {
        let candidates = vec![SocketCandidate {
            ip: "192.168.1.20".into(),
            port: 49152,
            kind: CandidateKind::Host,
        }];
        let quic = QuicOffer {
            port: 49153,
            cert_sha256_hex: "cd".repeat(32),
            srflx: Some("203.0.113.4:61001".parse().unwrap()),
        };
        let relay = "wss://zeron.example/screen/sess-1/ws";
        let sdp = encode_screen_sdp_relayed(
            "sess-1",
            "tok",
            49152,
            Some(&quic),
            &candidates,
            Some(relay),
        );
        assert!(
            sdp.contains("a=comet-quic:49153\r\n"),
            "old viewers keep the port"
        );
        assert!(sdp.contains("a=comet-quic-srflx:203.0.113.4:61001\r\n"));
        assert!(sdp.contains("a=comet-relay:wss://zeron.example/screen/sess-1/ws\r\n"));
        let parsed = parse_screen_sdp(&sdp).expect("parse");
        assert_eq!(parsed.quic, Some(quic));
        assert_eq!(parsed.relay_url.as_deref(), Some(relay));
        assert_eq!(parsed.candidates, candidates);
    }

    #[test]
    fn relay_lines_that_are_not_websockets_are_ignored() {
        let sdp = encode_screen_sdp(
            "s",
            "t",
            1,
            None,
            &[SocketCandidate {
                ip: "127.0.0.1".into(),
                port: 1,
                kind: CandidateKind::Host,
            }],
        );
        let parsed =
            parse_screen_sdp(&format!("{sdp}a=comet-relay:https://evil.example/\r\n")).unwrap();
        assert_eq!(parsed.relay_url, None);
        // An srflx mapping without a QUIC offer has nothing to attach to.
        let parsed =
            parse_screen_sdp(&format!("{sdp}a=comet-quic-srflx:203.0.113.4:5\r\n")).unwrap();
        assert_eq!(parsed.quic, None);
    }

    #[test]
    fn offer_answer_ice_serde_camel_case() {
        let offer = ScreenOffer {
            session_id: "s1".into(),
            role: ScreenRole::Preview,
            offer: SessionDescription {
                typ: "offer".into(),
                sdp: encode_screen_sdp(
                    "s1",
                    "pwd",
                    1,
                    None,
                    &[SocketCandidate {
                        ip: "127.0.0.1".into(),
                        port: 1,
                        kind: CandidateKind::Host,
                    }],
                ),
            },
        };
        let json = serde_json::to_value(&offer).expect("json");
        assert_eq!(json["sessionId"], "s1");
        assert_eq!(json["role"], "preview");
        assert_eq!(json["offer"]["type"], "offer");
        let back: ScreenOffer = serde_json::from_value(json).expect("de");
        assert_eq!(back, offer);

        let ice = ScreenIce {
            session_id: "s1".into(),
            candidate: IceCandidate {
                candidate: "candidate:1 1 TCP 1 127.0.0.1 1 typ host".into(),
                sdp_mid: Some("0".into()),
                sdp_m_line_index: Some(0),
            },
        };
        let json = serde_json::to_value(&ice).expect("json");
        assert_eq!(json["candidate"]["sdpMid"], "0");
        let back: ScreenIce = serde_json::from_value(json).expect("de");
        assert_eq!(back, ice);

        let answer = ScreenAnswer {
            session_id: "s1".into(),
            answer: SessionDescription {
                typ: "answer".into(),
                sdp: "v=0\r\n".into(),
            },
        };
        let json = serde_json::to_value(&answer).expect("json");
        assert_eq!(json["answer"]["type"], "answer");
        let back: ScreenAnswer = serde_json::from_value(json).expect("de");
        assert_eq!(back, answer);
    }

    #[test]
    fn capability_sidecar_serde() {
        let cap = ScreenCapability::granted(2);
        let json = serde_json::to_value(&cap).expect("json");
        assert_eq!(json["canShare"], true);
        assert_eq!(json["permission"], "granted");
        assert_eq!(json["displayCount"], 2);
        let back: ScreenCapability = serde_json::from_value(json).expect("de");
        assert_eq!(back, cap);
    }

    #[test]
    fn hide_screen_ui_when_no_displays() {
        assert!(hide_screen_ui(&ScreenCapability::unsupported()));
        assert!(hide_screen_ui(&ScreenCapability::granted(0)));
        assert!(!hide_screen_ui(&ScreenCapability::denied()));
        assert!(!hide_screen_ui(&ScreenCapability::granted(1)));
        // Old host: canShare true, displayCount omitted (defaults 0).
        let legacy: ScreenCapability = serde_json::from_value(serde_json::json!({
            "supported": true,
            "permission": "granted",
            "canShare": true
        }))
        .expect("legacy");
        assert_eq!(legacy.display_count, 0);
        assert!(!hide_screen_ui(&legacy));
    }

    #[test]
    fn virtual_display_fields_are_optional_on_the_wire() {
        // A host from before virtual displays: none of the new fields.
        let listed: ListDisplaysResult = serde_json::from_value(serde_json::json!({
            "displays": [{ "id": 1, "width": 1512, "height": 982, "isDefault": true }],
            "capability": { "supported": true, "permission": "granted", "canShare": true }
        }))
        .expect("old ListDisplays");
        assert!(!listed.virtual_displays);
        assert!(!listed.fitted_mirror);
        assert!(!listed.displays[0].is_virtual);

        let start: ScreenStart = serde_json::from_value(serde_json::json!({
            "sessionId": "s1",
            "role": "share",
            "offer": { "type": "offer", "sdp": "v=0" }
        }))
        .expect("old ScreenStart");
        assert_eq!(start.virtual_display, None);
        assert!(!start.fitted_mirror);
        // A mirrored share looks to an old viewer exactly as it always did.
        let json = serde_json::to_value(&start).expect("json");
        assert!(json.get("virtualDisplay").is_none());
        assert!(json.get("fittedMirror").is_none());

        // A host with virtual displays but from before fitted mirrors.
        let listed: ListDisplaysResult = serde_json::from_value(serde_json::json!({
            "displays": [{ "id": 1, "width": 3440, "height": 1440, "isDefault": true }],
            "capability": { "supported": true, "permission": "granted", "canShare": true },
            "virtualDisplays": true
        }))
        .expect("ListDisplays without fittedMirror");
        assert!(listed.virtual_displays);
        assert!(!listed.fitted_mirror);
    }

    #[test]
    fn fitted_mirror_fields_round_trip() {
        let listed = ListDisplaysResult {
            displays: vec![ScreenDisplay {
                id: 1,
                width: 3440,
                height: 1440,
                is_default: true,
                is_virtual: false,
            }],
            capability: ScreenCapability::granted(1),
            virtual_displays: true,
            fitted_mirror: true,
        };
        let json = serde_json::to_value(&listed).expect("json");
        assert_eq!(json["fittedMirror"], true);
        let back: ListDisplaysResult = serde_json::from_value(json).expect("de");
        assert_eq!(back, listed);

        let start = ScreenStart {
            session_id: "s1".into(),
            role: ScreenRole::Share,
            offer: SessionDescription {
                typ: "offer".into(),
                sdp: "v=0".into(),
            },
            virtual_display: Some(ScreenVirtualDisplay {
                width: 640,
                height: 1244,
                scale: 2,
            }),
            fitted_mirror: true,
        };
        let json = serde_json::to_value(&start).expect("json");
        assert_eq!(json["fittedMirror"], true);
        let back: ScreenStart = serde_json::from_value(json).expect("de");
        assert_eq!(back, start);
    }

    #[test]
    fn virtual_display_messages_serde_camel_case() {
        let listed = ListDisplaysResult {
            displays: vec![ScreenDisplay {
                id: 7,
                width: 640,
                height: 1244,
                is_default: false,
                is_virtual: true,
            }],
            capability: ScreenCapability::granted(1),
            virtual_displays: true,
            fitted_mirror: false,
        };
        let json = serde_json::to_value(&listed).expect("json");
        assert_eq!(json["virtualDisplays"], true);
        assert_eq!(json["displays"][0]["isVirtual"], true);
        let back: ListDisplaysResult = serde_json::from_value(json).expect("de");
        assert_eq!(back, listed);

        let start = ScreenStart {
            session_id: "s1".into(),
            role: ScreenRole::Share,
            offer: SessionDescription {
                typ: "offer".into(),
                sdp: "v=0".into(),
            },
            virtual_display: Some(ScreenVirtualDisplay {
                width: 640,
                height: 1244,
                scale: 2,
            }),
            fitted_mirror: false,
        };
        let json = serde_json::to_value(&start).expect("json");
        assert_eq!(
            json["virtualDisplay"],
            serde_json::json!({ "width": 640, "height": 1244, "scale": 2 })
        );
        let back: ScreenStart = serde_json::from_value(json).expect("de");
        assert_eq!(back, start);

        let resize = ResizeScreenDisplay {
            session_id: "s1".into(),
            viewport: ScreenViewport::new(750, 381),
        };
        let json = serde_json::to_value(&resize).expect("json");
        assert_eq!(
            json,
            serde_json::json!({
                "sessionId": "s1",
                "viewport": { "width": 750, "height": 381 }
            })
        );
        let back: ResizeScreenDisplay = serde_json::from_value(json).expect("de");
        assert_eq!(back, resize);

        let desktop = serde_json::to_value(ScreenViewport::desktop(1400, 900)).expect("json");
        assert_eq!(
            desktop,
            serde_json::json!({ "width": 1400, "height": 900, "desktop": true })
        );
        let back: ScreenViewport = serde_json::from_value(desktop).expect("de");
        assert!(back.desktop);
    }

    #[test]
    fn share_settings_default_off() {
        assert!(!ScreenShareSettings::default().allow_remote);
        let empty: ScreenShareSettings = serde_json::from_str("{}").expect("empty");
        assert!(!empty.allow_remote);
        let on = ScreenShareSettings { allow_remote: true };
        assert_eq!(
            serde_json::to_value(on).expect("json"),
            serde_json::json!({ "allowRemote": true })
        );
        assert!(SHARING_OFF_ERROR.starts_with(SHARING_OFF_MARKER));
    }

    #[test]
    fn screen_app_mode_messages_serde_camel_case() {
        assert_eq!(methods::LIST_SCREEN_APPS, "ListScreenApps");
        assert_eq!(methods::FOCUS_SCREEN_APP, "FocusScreenApp");

        let empty_params: ListScreenAppsParams = serde_json::from_str("{}").expect("empty");
        assert_eq!(empty_params.session_id, None);
        let with_session: ListScreenAppsParams =
            serde_json::from_value(serde_json::json!({ "sessionId": "s1" })).expect("session");
        assert_eq!(with_session.session_id.as_deref(), Some("s1"));

        let listed = ListScreenAppsResult {
            apps: vec![
                ScreenApp {
                    pid: 42,
                    bundle_id: Some("com.apple.Safari".into()),
                    name: "Safari".into(),
                    active: true,
                    icon_png: Some("iVBORw==".into()),
                    windows: vec![ScreenAppWindow {
                        window_id: 9001,
                        title: "Docs".into(),
                        width: 1200.0,
                        height: 800.0,
                        minimized: false,
                        staged: true,
                    }],
                },
                ScreenApp {
                    pid: 43,
                    bundle_id: None,
                    name: "Helper".into(),
                    active: false,
                    icon_png: None,
                    windows: Vec::new(),
                },
            ],
            accessibility_granted: true,
        };
        let json = serde_json::to_value(&listed).expect("json");
        assert_eq!(json["accessibilityGranted"], true);
        assert_eq!(json["apps"][0]["bundleId"], "com.apple.Safari");
        assert_eq!(json["apps"][0]["iconPng"], "iVBORw==");
        assert_eq!(json["apps"][0]["windows"][0]["windowId"], 9001);
        assert_eq!(json["apps"][0]["windows"][0]["staged"], true);
        assert!(json["apps"][1].get("bundleId").is_none());
        assert!(json["apps"][1].get("iconPng").is_none());
        let back: ListScreenAppsResult = serde_json::from_value(json).expect("de");
        assert_eq!(back, listed);

        let focus_params = FocusScreenAppParams {
            session_id: "s1".into(),
            pid: Some(42),
            window_id: Some(9001),
        };
        let json = serde_json::to_value(&focus_params).expect("json");
        assert_eq!(
            json,
            serde_json::json!({ "sessionId": "s1", "pid": 42, "windowId": 9001 })
        );
        let back: FocusScreenAppParams = serde_json::from_value(json).expect("de");
        assert_eq!(back, focus_params);

        let unstage_params: FocusScreenAppParams =
            serde_json::from_value(serde_json::json!({ "sessionId": "s1" })).expect("unstage");
        assert_eq!(unstage_params.pid, None);
        assert_eq!(unstage_params.window_id, None);

        let staged_reply = FocusScreenAppResult {
            staged: true,
            pid: Some(42),
            window_id: Some(9001),
            title: Some("Docs".into()),
            app_name: Some("Safari".into()),
        };
        let json = serde_json::to_value(&staged_reply).expect("json");
        assert_eq!(json["staged"], true);
        assert_eq!(json["windowId"], 9001);
        assert_eq!(json["appName"], "Safari");
        let back: FocusScreenAppResult = serde_json::from_value(json).expect("de");
        assert_eq!(back, staged_reply);

        let unstaged_reply = FocusScreenAppResult {
            staged: false,
            pid: None,
            window_id: None,
            title: None,
            app_name: None,
        };
        let json = serde_json::to_value(&unstaged_reply).expect("json");
        assert_eq!(json, serde_json::json!({ "staged": false }));
        let back: FocusScreenAppResult = serde_json::from_value(json).expect("de");
        assert_eq!(back, unstaged_reply);
    }
}
